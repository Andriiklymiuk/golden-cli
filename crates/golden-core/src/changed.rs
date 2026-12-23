//! Which requests of a collection differ from an earlier version of the same file.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

/// Keys an export tool rewrites on every save; they say nothing about the request.
const EXPORT_NOISE: [&str; 3] = ["id", "_postman_id", "uid"];

#[derive(Debug, PartialEq)]
pub struct Selection {
    /// Every request of the file, in run order.
    pub total: usize,
    pub changed: Vec<String>,
    pub needed: Vec<Needed>,
}

/// A request that did not change, but sets a variable a selected request reads.
#[derive(Debug, PartialEq)]
pub struct Needed {
    pub id: String,
    pub variable: String,
    pub by: String,
}

impl Selection {
    pub fn ids(&self) -> HashSet<String> {
        self.changed
            .iter()
            .cloned()
            .chain(self.needed.iter().map(|needed| needed.id.clone()))
            .collect()
    }
}

/// `before` is the earlier version of the file; `None` when it did not exist or could not be read.
pub fn select(before: Option<&Value>, now: &Value) -> Selection {
    let known: HashMap<String, String> = before
        .map(|collection| {
            requests(collection)
                .into_iter()
                .map(|request| (request.id, request.definition))
                .collect()
        })
        .unwrap_or_default();
    let requests = requests(now);

    let mut selected: Vec<bool> = requests
        .iter()
        .map(|request| known.get(&request.id) != Some(&request.definition))
        .collect();
    let changed: Vec<String> = requests
        .iter()
        .zip(&selected)
        .filter(|(_, is_selected)| **is_selected)
        .map(|(request, _)| request.id.clone())
        .collect();

    let mut needed: Vec<(usize, Needed)> = Vec::new();
    let mut to_visit: Vec<usize> = (0..requests.len()).filter(|i| selected[*i]).collect();
    while let Some(index) = to_visit.pop() {
        let reader = &requests[index];
        for variable in &reader.reads {
            if reader.sets_before_sending.contains(variable) {
                continue;
            }
            let setter = (0..index)
                .rev()
                .find(|earlier| requests[*earlier].sets.contains(variable));
            if let Some(setter) = setter.filter(|setter| !selected[*setter]) {
                selected[setter] = true;
                to_visit.push(setter);
                needed.push((
                    setter,
                    Needed {
                        id: requests[setter].id.clone(),
                        variable: variable.clone(),
                        by: reader.id.clone(),
                    },
                ));
            }
        }
    }
    needed.sort_by_key(|(index, _)| *index);

    Selection {
        total: requests.len(),
        changed,
        needed: needed.into_iter().map(|(_, needed)| needed).collect(),
    }
}

struct RequestEntry {
    id: String,
    /// The request and everything above it that shapes how it runs.
    definition: String,
    reads: Vec<String>,
    sets: Vec<String>,
    sets_before_sending: Vec<String>,
}

fn requests(collection: &Value) -> Vec<RequestEntry> {
    let mut found = Vec::new();
    let shared = Shared {
        definition: canonical(&without(collection, &["item", "info", "variable"])),
        scripts: scripts(collection, None),
    };
    let variables = Variables::of(collection);
    if let Some(items) = collection.get("item").and_then(Value::as_array) {
        collect(items, "", &shared, &variables, &mut found);
    }
    found
}

/// The collection's own variables: a request depends only on the ones it reads.
struct Variables {
    by_name: HashMap<String, String>,
    all: String,
}

impl Variables {
    fn of(collection: &Value) -> Variables {
        let list = collection.get("variable");
        let by_name = list
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|variable| {
                let name = variable.get("key").and_then(Value::as_str)?;
                Some((name.to_string(), canonical(variable)))
            })
            .collect();
        Variables {
            by_name,
            all: list.map(canonical).unwrap_or_default(),
        }
    }

    fn read_by(&self, reads: &[String], scripts: &str) -> String {
        if reads_by_computed_name(scripts) {
            return self.all.clone();
        }
        let mut read: Vec<&str> = reads
            .iter()
            .filter_map(|name| self.by_name.get(name).map(String::as_str))
            .collect();
        read.sort_unstable();
        read.join(",")
    }
}

/// What a collection or folder hands down to the requests inside it.
struct Shared {
    definition: String,
    scripts: String,
}

fn collect(
    items: &[Value],
    prefix: &str,
    shared: &Shared,
    variables: &Variables,
    found: &mut Vec<RequestEntry>,
) {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for item in items {
        let name = item.get("name").and_then(Value::as_str).unwrap_or("");
        let count = seen.entry(name).or_insert(0);
        *count += 1;
        let own = if *count == 1 {
            name.to_string()
        } else {
            format!("{name}#{count}")
        };
        let id = if prefix.is_empty() {
            own
        } else {
            format!("{prefix}/{own}")
        };

        if let Some(children) = item.get("item").and_then(Value::as_array) {
            let inside = Shared {
                definition: format!(
                    "{}\n{}",
                    shared.definition,
                    canonical(&without(item, &["item"]))
                ),
                scripts: format!("{}\n{}", shared.scripts, scripts(item, None)),
            };
            collect(children, &id, &inside, variables, found);
            continue;
        }

        let own_definition = canonical(item);
        let own_scripts = scripts(item, None);
        let visible_scripts = format!("{}\n{own_scripts}", shared.scripts);
        let mut reads =
            crate::subst::placeholders(&format!("{}\n{own_definition}", shared.definition));
        for name in names(read_calls(), &visible_scripts) {
            if !reads.contains(&name) {
                reads.push(name);
            }
        }
        found.push(RequestEntry {
            id,
            definition: format!(
                "{}\n{own_definition}\n{}",
                shared.definition,
                variables.read_by(&reads, &visible_scripts)
            ),
            reads,
            sets: names(set_calls(), &own_scripts),
            sets_before_sending: names(set_calls(), &scripts(item, Some("prerequest"))),
        });
    }
}

fn without(value: &Value, keys: &[&str]) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .filter(|(key, _)| !keys.contains(&key.as_str()))
                .map(|(key, field)| (key.clone(), field.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Keys sorted and export noise dropped, so only a real edit changes the text.
fn canonical(value: &Value) -> String {
    let mut text = String::new();
    write_canonical(value, &mut text);
    text
}

fn write_canonical(value: &Value, text: &mut String) {
    match value {
        Value::Object(fields) => {
            let mut keys: Vec<&String> = fields
                .keys()
                .filter(|key| !EXPORT_NOISE.contains(&key.as_str()))
                .collect();
            keys.sort();
            text.push('{');
            for (position, key) in keys.into_iter().enumerate() {
                if position > 0 {
                    text.push(',');
                }
                text.push_str(&Value::from(key.as_str()).to_string());
                text.push(':');
                write_canonical(&fields[key], text);
            }
            text.push('}');
        }
        Value::Array(items) => {
            text.push('[');
            for (position, item) in items.iter().enumerate() {
                if position > 0 {
                    text.push(',');
                }
                write_canonical(item, text);
            }
            text.push(']');
        }
        other => text.push_str(&other.to_string()),
    }
}

/// The source of an item's own scripts; `listen` narrows it to one event.
fn scripts(item: &Value, listen: Option<&str>) -> String {
    let Some(events) = item.get("event").and_then(Value::as_array) else {
        return String::new();
    };
    events
        .iter()
        .filter(|event| {
            listen.is_none_or(|wanted| event.get("listen").and_then(Value::as_str) == Some(wanted))
        })
        .filter_map(|event| event.get("script")?.get("exec"))
        .map(|exec| match exec {
            Value::Array(lines) => lines
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n"),
            Value::String(source) => source.clone(),
            _ => String::new(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn set_calls() -> &'static Regex {
    static CALLS: OnceLock<Regex> = OnceLock::new();
    CALLS.get_or_init(|| {
        Regex::new(r#"(?:\.set|setEnvironmentVariable|setGlobalVariable)\(\s*['"`]([^'"`]+)['"`]"#)
            .expect("valid pattern")
    })
}

fn read_calls() -> &'static Regex {
    static CALLS: OnceLock<Regex> = OnceLock::new();
    CALLS.get_or_init(|| {
        Regex::new(
            r#"(?:variables|environment|globals|collectionVariables)\.get\(\s*['"`]([^'"`]+)['"`]"#,
        )
        .expect("valid pattern")
    })
}

/// True when a script reads a variable whose name is not one plain string, or fills placeholders in a text.
fn reads_by_computed_name(scripts: &str) -> bool {
    static ANY_READ: OnceLock<Regex> = OnceLock::new();
    static PLAIN_READ: OnceLock<Regex> = OnceLock::new();
    static WHOLE_SCOPE: OnceLock<Regex> = OnceLock::new();
    const SCOPE: &str = r"(?:variables|environment|globals|collectionVariables)\.get\(";
    let any_read = ANY_READ.get_or_init(|| Regex::new(SCOPE).expect("valid pattern"));
    let plain_read = PLAIN_READ.get_or_init(|| {
        Regex::new(&format!(r#"{SCOPE}\s*(?:'[^']*'|"[^"]*"|`[^`$]*`)\s*\)"#))
            .expect("valid pattern")
    });
    let whole_scope =
        WHOLE_SCOPE.get_or_init(|| Regex::new(r"replaceIn\(|\.toObject\(").expect("valid pattern"));
    whole_scope.is_match(scripts)
        || any_read.find_iter(scripts).count() > plain_read.find_iter(scripts).count()
}

fn names(calls: &Regex, source: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for call in calls.captures_iter(source) {
        let name = call[1].to_string();
        if !found.contains(&name) {
            found.push(name);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request(name: &str, url: &str) -> Value {
        json!({"name": name, "request": {"method": "GET", "url": url}})
    }

    fn with_test_script(mut item: Value, source: &str) -> Value {
        item["event"] = json!([{"listen": "test", "script": {"exec": [source]}}]);
        item
    }

    fn collection(items: Vec<Value>) -> Value {
        json!({"info": {"name": "C"}, "item": items})
    }

    #[test]
    fn an_identical_file_has_no_changed_request() {
        let file = collection(vec![request("a", "http://x/a"), request("b", "http://x/b")]);
        let selection = select(Some(&file), &file);
        assert_eq!(selection.total, 2);
        assert!(selection.changed.is_empty());
        assert!(selection.needed.is_empty());
    }

    #[test]
    fn export_ids_and_key_order_are_not_a_change() {
        let before = json!({"info": {"name": "C", "_postman_id": "1"}, "item": [
            {"id": "old", "name": "a", "request": {"method": "GET", "url": "http://x/a"}}
        ]});
        let now = json!({"info": {"name": "C", "_postman_id": "2"}, "item": [
            {"request": {"url": "http://x/a", "method": "GET"}, "name": "a", "id": "new"}
        ]});
        assert!(select(Some(&before), &now).changed.is_empty());
    }

    #[test]
    fn a_missing_earlier_version_selects_everything() {
        let file = collection(vec![request("a", "http://x/a"), request("b", "http://x/b")]);
        assert_eq!(select(None, &file).changed, ["a", "b"]);
    }

    #[test]
    fn a_renamed_or_added_request_is_changed_and_the_rest_is_not() {
        let before = collection(vec![request("a", "http://x/a"), request("b", "http://x/b")]);
        let now = collection(vec![
            request("a", "http://x/a"),
            request("b2", "http://x/b"),
            request("c", "http://x/c"),
        ]);
        assert_eq!(select(Some(&before), &now).changed, ["b2", "c"]);
    }

    #[test]
    fn a_changed_collection_variable_selects_only_the_requests_that_read_it() {
        let items = vec![
            request("reads it", "{{base}}/a"),
            request("does not", "http://x/b"),
            with_test_script(
                request("reads it in a script", "http://x/c"),
                "pm.variables.get('base');",
            ),
        ];
        let mut before = collection(items);
        before["variable"] =
            json!([{"key": "base", "value": "http://x"}, {"key": "unused", "value": "1"}]);
        let mut now = before.clone();
        now["variable"][0]["value"] = json!("http://y");
        assert_eq!(
            select(Some(&before), &now).changed,
            ["reads it", "reads it in a script"]
        );

        let mut unused_removed = before.clone();
        unused_removed["variable"] = json!([{"key": "base", "value": "http://x"}]);
        assert!(select(Some(&before), &unused_removed).changed.is_empty());
    }

    #[test]
    fn a_script_that_reads_variables_by_a_computed_name_depends_on_all_of_them() {
        let items = vec![
            with_test_script(
                request("computed", "http://x/a"),
                "pm.variables.get('pre' + suffix);",
            ),
            with_test_script(
                request("replaces", "http://x/b"),
                "pm.variables.replaceIn(text);",
            ),
            request("plain", "http://x/c"),
        ];
        let mut before = collection(items);
        before["variable"] = json!([{"key": "anything", "value": "1"}]);
        let mut now = before.clone();
        now["variable"][0]["value"] = json!("2");
        assert_eq!(
            select(Some(&before), &now).changed,
            ["computed", "replaces"]
        );
    }

    #[test]
    fn a_change_to_collection_auth_or_scripts_selects_every_request() {
        let before = collection(vec![request("a", "http://x/a"), request("b", "http://x/b")]);
        let mut with_auth = before.clone();
        with_auth["auth"] = json!({"type": "bearer", "bearer": [{"key": "token", "value": "t"}]});
        assert_eq!(select(Some(&before), &with_auth).changed, ["a", "b"]);

        let mut with_script = before.clone();
        with_script["event"] =
            json!([{"listen": "prerequest", "script": {"exec": ["console.log(1)"]}}]);
        assert_eq!(select(Some(&before), &with_script).changed, ["a", "b"]);
    }

    #[test]
    fn a_folder_change_selects_only_that_folder() {
        let folder = |script: &str| {
            json!({"name": "F", "event": [{"listen": "prerequest", "script": {"exec": [script]}}],
                "item": [request("in", "http://x/in")]})
        };
        let before = collection(vec![request("out", "http://x/out"), folder("")]);
        let now = collection(vec![
            request("out", "http://x/out"),
            folder("console.log(1)"),
        ]);
        assert_eq!(select(Some(&before), &now).changed, ["F/in"]);
    }

    #[test]
    fn the_nearest_earlier_setter_of_a_read_variable_is_needed_and_so_is_what_it_needs() {
        let before = collection(vec![
            with_test_script(
                request("signup", "http://x/signup"),
                "pm.environment.set('user', 'u');",
            ),
            with_test_script(
                request("login", "http://x/login?u={{user}}"),
                "pm.collectionVariables.set(\"token\", pm.response.json().token);",
            ),
            request("other", "http://x/other"),
            with_test_script(
                request("profile", "http://x/profile"),
                "pm.expect(pm.collectionVariables.get('token')).to.be.ok;",
            ),
        ]);
        let mut now = before.clone();
        now["item"][3]["request"]["url"] = json!("http://x/profile?v=2");

        let selection = select(Some(&before), &now);

        assert_eq!(selection.changed, ["profile"]);
        assert_eq!(
            selection.needed,
            [
                Needed {
                    id: "signup".into(),
                    variable: "user".into(),
                    by: "login".into()
                },
                Needed {
                    id: "login".into(),
                    variable: "token".into(),
                    by: "profile".into()
                },
            ]
        );
        assert_eq!(selection.ids().len(), 3);
    }

    #[test]
    fn a_request_that_sets_its_own_variable_before_sending_needs_nobody() {
        let mut signed = request("signed", "http://x/s?sig={{signature}}");
        signed["event"] = json!([{"listen": "prerequest", "script": {"exec": ["pm.variables.set('signature', 'abc');"]}}]);
        let before = collection(vec![
            with_test_script(
                request("first", "http://x/first"),
                "pm.variables.set('signature', 'old');",
            ),
            signed.clone(),
        ]);
        let mut now = before.clone();
        now["item"][1]["request"]["url"] = json!("http://x/s2?sig={{signature}}");

        let selection = select(Some(&before), &now);

        assert_eq!(selection.changed, ["signed"]);
        assert!(selection.needed.is_empty());
    }

    #[test]
    fn repeated_names_get_the_same_ids_as_the_runner_gives() {
        let file = collection(vec![
            request("get", "http://x/1"),
            request("get", "http://x/2"),
            json!({"name": "Admin", "item": [request("get", "http://x/3")]}),
        ]);
        assert_eq!(select(None, &file).changed, ["get", "get#2", "Admin/get"]);
    }
}
