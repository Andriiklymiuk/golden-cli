//! rquickjs implementation of the JsEngine trait.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_void, CStr, CString};
use std::rc::Rc;
use std::sync::OnceLock;

use rquickjs::{qjs, Context, Ctx, Function, Object, Runtime, Value};

use crate::http::HttpConfig;
use crate::sandbox::{
    JsEngine, RequestPatch, RequestView, ResponseView, Scope, ScopeOp, ScriptOutcome,
};

/// Longest a script may keep itself alive with timers.
const TIMER_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);

const CONSOLE_JS: &str = r#"
var console = (function() {
    function _fmt(args) {
        return Array.prototype.map.call(args, function(v) {
            if (v === null) return 'null';
            if (v === undefined) return 'undefined';
            if (typeof v === 'object' || typeof v === 'function') {
                try { return JSON.stringify(v); } catch(e) { return '[object]'; }
            }
            return String(v);
        }).join(' ');
    }
    return {
        log:   function() { __golden_log(_fmt(arguments)); },
        info:  function() { __golden_log(_fmt(arguments)); },
        warn:  function() { __golden_log(_fmt(arguments)); },
        error: function() { __golden_log(_fmt(arguments)); }
    };
})();
"#;

/// Module shims sit behind factories so a script pays for one only when it calls `require`.
fn prelude_source() -> String {
    use crate::sandbox::shims::{CRYPTO_JS, LODASH, UUID};
    format!(
        "var global=globalThis;var self=globalThis;var window=globalThis;\n\
         {CONSOLE_JS}\n\
         var require = (function () {{\n\
           var factories = {{\n\
             'lodash': function () {{ return ({LODASH}); }},\n\
             'crypto-js': function () {{ return ({CRYPTO_JS}); }},\n\
             'uuid': function () {{ return ({UUID}); }}\n\
           }};\n\
           var loaded = {{}};\n\
           function load(name) {{\n\
             if (!Object.prototype.hasOwnProperty.call(factories, name)) {{\n\
               throw \"Cannot find module '\" + name + \"'\";\n\
             }}\n\
             if (!Object.prototype.hasOwnProperty.call(loaded, name)) loaded[name] = factories[name]();\n\
             return loaded[name];\n\
           }}\n\
           load.define = function (name, factory) {{ factories[name] = factory; }};\n\
           return load;\n\
         }})();\n\
         {chai}\n\
         {prelude}",
        chai = include_str!("chai.js"),
        prelude = include_str!("prelude.js"),
    )
}

/// Shared, mutable state collected from a single script run.
#[derive(Default)]
struct Collector {
    assertions: Vec<crate::result::Assertion>,
    mutations: Vec<ScopeOp>,
    logs: Vec<String>,
    next_request: Option<Option<String>>,
    skip_request: bool,
}

static PRELUDE_BYTECODE: OnceLock<Vec<u8>> = OnceLock::new();

/// Scripts share the runtime but each gets a fresh context, so no global leaks between them.
pub struct RquickJsEngine {
    runtime: Result<Runtime, String>,
}

impl RquickJsEngine {
    pub fn new() -> Self {
        let runtime = Runtime::new().map_err(|e| e.to_string());
        if let Ok(rt) = &runtime {
            rt.set_max_stack_size(4 * 1024 * 1024);
        }
        RquickJsEngine { runtime }
    }
}

/// Parsing the assertion library costs ~15 ms per script, so it is compiled once per process.
fn eval_prelude(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    let bytecode = match PRELUDE_BYTECODE.get() {
        Some(bytecode) => bytecode,
        None => {
            let compiled = compile_to_bytecode(ctx, &prelude_source())?;
            PRELUDE_BYTECODE.get_or_init(|| compiled)
        }
    };
    run_bytecode(ctx, bytecode)
}

fn compile_to_bytecode(ctx: &Ctx<'_>, source: &str) -> rquickjs::Result<Vec<u8>> {
    const FILE_NAME: &CStr = c"prelude.js";
    let raw = ctx.as_raw().as_ptr();
    let terminated = CString::new(source)?;
    let flags = (qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY) as i32;
    // SAFETY: `raw` is the live context behind `ctx` and `terminated` outlives the call.
    unsafe {
        let function = qjs::JS_Eval(
            raw,
            terminated.as_ptr(),
            source.len() as _,
            FILE_NAME.as_ptr(),
            flags,
        );
        if qjs::JS_IsException(function) {
            return Err(rquickjs::Error::Exception);
        }
        let mut length = 0;
        let buffer = qjs::JS_WriteObject(
            raw,
            &mut length,
            function,
            qjs::JS_WRITE_OBJ_BYTECODE as i32,
        );
        qjs::JS_FreeValue(raw, function);
        if buffer.is_null() {
            return Err(rquickjs::Error::Exception);
        }
        let bytecode = std::slice::from_raw_parts(buffer, length as usize).to_vec();
        qjs::js_free(raw, buffer as *mut c_void);
        Ok(bytecode)
    }
}

fn run_bytecode(ctx: &Ctx<'_>, bytecode: &[u8]) -> rquickjs::Result<()> {
    let raw = ctx.as_raw().as_ptr();
    // SAFETY: `bytecode` only ever comes from `compile_to_bytecode` in this process.
    unsafe {
        let function = qjs::JS_ReadObject(
            raw,
            bytecode.as_ptr(),
            bytecode.len() as _,
            qjs::JS_READ_OBJ_BYTECODE as i32,
        );
        if qjs::JS_IsException(function) {
            return Err(rquickjs::Error::Exception);
        }
        let result = qjs::JS_EvalFunction(raw, function);
        if qjs::JS_IsException(result) {
            return Err(rquickjs::Error::Exception);
        }
        qjs::JS_FreeValue(raw, result);
    }
    Ok(())
}

impl Default for RquickJsEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl JsEngine for RquickJsEngine {
    fn run_script(
        &self,
        script: &str,
        vars: &HashMap<String, String>,
        request: &RequestView,
        response: Option<&ResponseView>,
        cfg: &HttpConfig,
    ) -> ScriptOutcome {
        let collector = Rc::new(RefCell::new(Collector::default()));
        let rt = match &self.runtime {
            Ok(rt) => rt,
            Err(e) => {
                return ScriptOutcome {
                    error: Some(e.clone()),
                    ..Default::default()
                }
            }
        };
        let ctx = match Context::full(rt) {
            Ok(c) => c,
            Err(e) => {
                return ScriptOutcome {
                    error: Some(e.to_string()),
                    ..Default::default()
                }
            }
        };

        let mut error: Option<String> = None;
        let mut request_patch = None;

        ctx.with(|ctx| {
            if let Err(e) = install_console(&ctx, collector.clone()) {
                error = Some(format!("console install failed: {e}"));
                return;
            }
            if let Err(e) = install_pm(&ctx, collector.clone(), vars, request, response, cfg) {
                error = Some(format!("pm install failed: {e}"));
                return;
            }
            if let Err(e) = ctx.eval::<(), _>(script) {
                error = Some(js_error_string(&ctx, e));
                return;
            }
            if let Err(e) = settle(&ctx) {
                error = Some(e);
                return;
            }
            match ctx.eval::<String, _>("__pm_finish()") {
                Ok(report) => {
                    request_patch = serde_json::from_str::<serde_json::Value>(&report)
                        .ok()
                        .and_then(|report| RequestPatch::from_json(report.get("patch")?));
                }
                Err(e) => error = Some(js_error_string(&ctx, e)),
            }
        });

        let c = collector.borrow();
        ScriptOutcome {
            assertions: c.assertions.clone(),
            mutations: c.mutations.clone(),
            logs: c.logs.clone(),
            error,
            next_request: c.next_request.clone(),
            request_patch,
            skip_request: c.skip_request,
        }
    }
}

fn settle(ctx: &Ctx<'_>) -> Result<(), String> {
    let started = std::time::Instant::now();
    loop {
        while ctx.execute_pending_job() {}
        let delay_ms: f64 = ctx
            .eval("__pm_timer_delay()")
            .map_err(|e| js_error_string(ctx, e))?;
        if delay_ms < 0.0 {
            return Ok(());
        }
        let delay = std::time::Duration::from_millis(delay_ms as u64);
        if started.elapsed() + delay > TIMER_BUDGET {
            return Err(format!(
                "script timers ran past {} s",
                TIMER_BUDGET.as_secs()
            ));
        }
        std::thread::sleep(delay);
        ctx.eval::<(), _>("__pm_timer_fire()")
            .map_err(|e| js_error_string(ctx, e))?;
    }
}

/// Turn an rquickjs error into a readable string, pulling the JS exception message
/// out of the context when the error is an Exception.
fn js_error_string(ctx: &Ctx<'_>, e: rquickjs::Error) -> String {
    if e.is_exception() {
        let exc = ctx.catch();
        if let Some(s) = exc.as_string() {
            if let Ok(msg) = s.to_string() {
                return msg;
            }
        }
        if let Some(obj) = exc.as_object() {
            if let Ok(msg) = obj.get::<_, String>("message") {
                return msg;
            }
        }
    }
    e.to_string()
}

/// Normalize a `pm.sendRequest` header spec into `(name, value)` pairs.
///
/// Newman/the extension forward the request's full header set, so accept either
/// shape the SDK emits:
///   * an object map `{ "X-Token": "secret" }`, or
///   * an array of header objects `[{ key, value, disabled? }]`.
///
/// Disabled entries are dropped (matching how the executor skips disabled headers).
fn headers_from_value(v: Value<'_>) -> Vec<(String, String)> {
    if let Some(arr) = v.as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr.iter::<Value>().flatten() {
            let Some(o) = item.into_object() else {
                continue;
            };
            if o.get::<_, bool>("disabled").unwrap_or(false) {
                continue;
            }
            let key: String = o.get("key").unwrap_or_default();
            if key.is_empty() {
                continue;
            }
            let value: String = o.get("value").unwrap_or_default();
            out.push((key, value));
        }
        out
    } else if let Some(o) = v.into_object() {
        o.keys::<String>()
            .flatten()
            .map(|k| {
                let value: String = o.get(k.as_str()).unwrap_or_default();
                (k, value)
            })
            .collect()
    } else {
        Vec::new()
    }
}

/// console.log/info/warn/error -> push formatted line into the collector.
///
/// Strategy: register a native Rust function `__golden_log` that takes a single
/// pre-formatted string, then wire `console.log` etc. as JS shims that call
/// `Array.from(arguments).map(String).join(" ")` before forwarding to it.
/// This avoids the rquickjs variadic-closure lifetime puzzle entirely.
fn install_console(
    ctx: &Ctx<'_>,
    collector: Rc<RefCell<Collector>>,
) -> Result<(), rquickjs::Error> {
    // Native sink: __golden_log(parts: Rest<String>)
    // rquickjs coerces each JS arg to String automatically (Rest<T> where T: FromJs).
    let col = collector;
    let native_log = Function::new(
        ctx.clone(),
        move |parts: rquickjs::function::Rest<String>| {
            let line = parts.0.join(" ");
            col.borrow_mut().logs.push(line);
        },
    )?;
    ctx.globals().set("__golden_log", native_log)?;

    Ok(())
}

fn install_pm(
    ctx: &Ctx<'_>,
    collector: Rc<RefCell<Collector>>,
    vars: &HashMap<String, String>,
    request: &RequestView,
    response: Option<&ResponseView>,
    cfg: &HttpConfig,
) -> Result<(), rquickjs::Error> {
    // Base `pm` object: surface members added by the prelude.
    let pm = Object::new(ctx.clone())?;
    ctx.globals().set("pm", pm)?;

    // __pm_record(name, passed, error|null) -> push Assertion into the collector.
    {
        let col = collector.clone();
        let record = Function::new(
            ctx.clone(),
            move |name: String, passed: bool, error: Value<'_>, skipped: bool| {
                let err_msg = if error.is_null() || error.is_undefined() {
                    None
                } else if let Some(s) = error.as_string() {
                    s.to_string().ok()
                } else {
                    None
                };
                col.borrow_mut().assertions.push(crate::result::Assertion {
                    name,
                    passed,
                    error: err_msg,
                    skipped,
                });
            },
        )?;
        ctx.globals().set("__pm_record", record)?;
    }

    // ---- request snapshot (always present) ----
    {
        let rq = Object::new(ctx.clone())?;
        rq.set("method", request.method.clone())?;
        rq.set("url", request.url.clone())?;
        let hdrs = Object::new(ctx.clone())?;
        for (k, v) in &request.headers {
            hdrs.set(k.as_str(), v.clone())?;
        }
        rq.set("__headers", hdrs)?;
        let header_list = rquickjs::Array::new(ctx.clone())?;
        for (index, (k, v)) in request.headers.iter().enumerate() {
            let pair = rquickjs::Array::new(ctx.clone())?;
            pair.set(0, k.as_str())?;
            pair.set(1, v.as_str())?;
            header_list.set(index, pair)?;
        }
        rq.set("__header_list", header_list)?;
        match &request.body {
            Some(b) => rq.set("body", b.clone())?,
            None => rq.set("body", rquickjs::Undefined)?,
        }
        ctx.globals().set("__pm_request", rq)?;
    }

    // ---- response snapshot (test scripts only) ----
    if let Some(r) = response {
        let rs = Object::new(ctx.clone())?;
        rs.set("code", r.code)?;
        rs.set("status", r.status_text.clone())?;
        rs.set("text", r.body.clone())?;
        rs.set("responseTime", r.time_ms as f64)?;
        let hdrs = Object::new(ctx.clone())?;
        let header_list = rquickjs::Array::new(ctx.clone())?;
        for (index, (k, v)) in r.headers.iter().enumerate() {
            hdrs.set(k.to_ascii_lowercase().as_str(), v.clone())?;
            let pair = rquickjs::Array::new(ctx.clone())?;
            pair.set(0, k.as_str())?;
            pair.set(1, v.as_str())?;
            header_list.set(index, pair)?;
        }
        rs.set("__headers", hdrs)?;
        rs.set("__header_list", header_list)?;
        ctx.globals().set("__pm_response", rs)?;
    }

    // ---- variable read map: __pm_vars[key] -> value ----
    {
        let vmap = Object::new(ctx.clone())?;
        for (k, v) in vars {
            vmap.set(k.as_str(), v.clone())?;
        }
        ctx.globals().set("__pm_vars", vmap)?;

        let typed = Object::new(ctx.clone())?;
        for (k, json) in &request.typed_vars {
            if let Ok(value) = ctx.json_parse(json.as_str()) {
                typed.set(k.as_str(), value)?;
            }
        }
        ctx.globals().set("__pm_typed", typed)?;

        let cookies = Object::new(ctx.clone())?;
        for (name, value) in &request.cookies {
            cookies.set(name.as_str(), value.clone())?;
        }
        ctx.globals().set("__pm_cookies", cookies)?;
    }

    // ---- pm.info + pm.iterationData inputs ----
    {
        let info = Object::new(ctx.clone())?;
        info.set("requestName", request.name.clone())?;
        info.set("requestId", request.name.clone())?;
        info.set("iteration", request.iteration as f64)?;
        info.set("iterationCount", request.iteration_count as f64)?;
        let event_name = if response.is_some() {
            "test"
        } else {
            "prerequest"
        };
        info.set("eventName", event_name)?;
        ctx.globals().set("__pm_info", info)?;
        ctx.globals()
            .set("__pm_location", request.location.clone())?;

        let data = Object::new(ctx.clone())?;
        for (k, v) in &request.data {
            data.set(k.as_str(), v.clone())?;
        }
        ctx.globals().set("__pm_data", data)?;
    }

    // ---- native setNextRequest recorder: __pm_set_next(name|null) ----
    {
        let col = collector.clone();
        let set_next = Function::new(ctx.clone(), move |name: Value<'_>| {
            let next = if name.is_null() || name.is_undefined() {
                None
            } else {
                name.as_string().and_then(|s| s.to_string().ok())
            };
            col.borrow_mut().next_request = Some(next);
        })?;
        ctx.globals().set("__pm_set_next", set_next)?;
    }

    {
        let col = collector.clone();
        let skip = Function::new(ctx.clone(), move || {
            col.borrow_mut().skip_request = true;
        })?;
        ctx.globals().set("__pm_skip", skip)?;

        let dynamic = Function::new(ctx.clone(), |token: String| -> Option<String> {
            crate::subst::resolve_dynamic(&token)
        })?;
        ctx.globals().set("__pm_dynamic", dynamic)?;
    }

    // ---- native mutation recorder: __pm_mutate(op, scope, key, value|null, json|null) ----
    {
        let col = collector.clone();
        let mutate = Function::new(
            ctx.clone(),
            move |op: String, scope: String, key: String, value: Value<'_>, json: Value<'_>| {
                let sc = match scope.as_str() {
                    "environment" => Scope::Environment,
                    "globals" => Scope::Globals,
                    "variables" => Scope::Local,
                    _ => Scope::Collection,
                };
                let val_str = if value.is_null() || value.is_undefined() {
                    None
                } else if let Some(s) = value.as_string() {
                    s.to_string().ok()
                } else {
                    None
                };
                let m = if op == "unset" {
                    ScopeOp::Unset { scope: sc, key }
                } else {
                    ScopeOp::Set {
                        scope: sc,
                        key,
                        value: val_str.unwrap_or_default(),
                        json: json.as_string().and_then(|s| s.to_string().ok()),
                    }
                };
                col.borrow_mut().mutations.push(m);
            },
        )?;
        ctx.globals().set("__pm_mutate", mutate)?;
    }

    // ---- pm.sendRequest native bridge ----
    // Returns a JSON string that the JS wrapper parses; avoids Object<'js> lifetime trouble.
    {
        let cfg = cfg.clone();
        let vars = vars.clone();
        let send_fn = Function::new(ctx.clone(), move |spec: Value<'_>| -> String {
            use crate::model::{Header, Request, Url};
            // Accept a string URL or an object {url, method, body}.
            let (method, url, headers, body) = if let Some(s) = spec.as_string() {
                (
                    "GET".to_string(),
                    s.to_string().unwrap_or_default(),
                    Vec::new(),
                    None,
                )
            } else if let Some(o) = spec.as_object() {
                let url: String = o.get("url").unwrap_or_default();
                let method: String = o.get("method").unwrap_or_else(|_| "GET".to_string());
                let body: Option<String> = o.get::<_, String>("body").ok();
                // Newman/extension forward the full header set; accept `header` or
                // `headers`, each either an object `{ name: value }` or an array of
                // `{ key, value, disabled? }` (Postman's request-header shape).
                let headers = o
                    .get::<_, Value>("header")
                    .ok()
                    .filter(|v| !v.is_null() && !v.is_undefined())
                    .or_else(|| {
                        o.get::<_, Value>("headers")
                            .ok()
                            .filter(|v| !v.is_null() && !v.is_undefined())
                    })
                    .map(headers_from_value)
                    .unwrap_or_default();
                (method, url, headers, body)
            } else {
                ("GET".to_string(), String::new(), Vec::new(), None)
            };
            let req = Request {
                auth: None,
                method,
                url: Url::Raw(url),
                header: headers
                    .into_iter()
                    .map(|(k, v): (String, String)| Header {
                        key: k,
                        value: v,
                        disabled: false,
                        extra: serde_json::Map::new(),
                    })
                    .collect(),
                body: body.map(|raw| crate::model::Body {
                    options: None,
                    mode: "raw".into(),
                    raw: Some(serde_json::Value::String(raw)),
                    graphql: None,
                    urlencoded: Vec::new(),
                    formdata: vec![],
                }),
            };
            match crate::http::send(&req, &vars, &cfg) {
                Ok(resp) => {
                    let text = String::from_utf8_lossy(&resp.body).to_string();
                    // Escape the text safely for inclusion in JSON
                    let text_escaped =
                        serde_json::to_string(&text).unwrap_or_else(|_| "\"\"".to_string());
                    // Postman's `res.status` is the HTTP reason phrase (e.g. "OK",
                    // "Created"); `res.code` is the numeric code. Emit the canonical
                    // reason string so callbacks that check `res.status === 'OK'` work.
                    let status_text = reqwest::StatusCode::from_u16(resp.status)
                        .ok()
                        .and_then(|s| s.canonical_reason())
                        .unwrap_or("");
                    let status_escaped =
                        serde_json::to_string(status_text).unwrap_or_else(|_| "\"\"".to_string());
                    let headers =
                        serde_json::to_string(&resp.headers).unwrap_or_else(|_| "[]".to_string());
                    format!(
                        r#"{{"code":{},"status":{},"responseTime":{},"text":{},"headers":{},"__error":null}}"#,
                        resp.status, status_escaped, resp.time_ms, text_escaped, headers,
                    )
                }
                Err(e) => {
                    let e_escaped =
                        serde_json::to_string(&e).unwrap_or_else(|_| "\"error\"".to_string());
                    format!(r#"{{"__error":{}}}"#, e_escaped)
                }
            }
        })?;
        ctx.globals().set("__pm_send", send_fn)?;
    }

    // Evaluate the prelude (defines pm.test, pm.expect, pm.request, pm.response, scopes, sendRequest).
    eval_prelude(ctx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::HttpConfig;
    use crate::sandbox::{JsEngine, RequestView, ResponseView, Scope, ScopeOp};
    use std::collections::HashMap;

    fn req() -> RequestView {
        RequestView {
            method: "GET".into(),
            url: "http://x/y".into(),
            headers: vec![],
            body: None,
            ..Default::default()
        }
    }

    fn run(script: &str, resp: Option<&ResponseView>) -> ScriptOutcome {
        RquickJsEngine::new().run_script(
            script,
            &HashMap::new(),
            &req(),
            resp,
            &HttpConfig::default(),
        )
    }

    #[test]
    fn scripts_on_one_engine_do_not_share_globals() {
        let eng = RquickJsEngine::new();
        let first = eng.run_script(
            "globalThis.leaked = 1; var topLevel = 2; Array.prototype.leakedMethod = function () {};",
            &HashMap::new(),
            &req(),
            None,
            &HttpConfig::default(),
        );
        assert!(first.error.is_none(), "unexpected error: {:?}", first.error);
        let second = eng.run_script(
            "pm.test('clean scope', function () {\n\
               pm.expect(typeof leaked).to.eql('undefined');\n\
               pm.expect(typeof topLevel).to.eql('undefined');\n\
               pm.expect(typeof [].leakedMethod).to.eql('undefined');\n\
             });",
            &HashMap::new(),
            &req(),
            None,
            &HttpConfig::default(),
        );
        assert!(
            second.error.is_none(),
            "unexpected error: {:?}",
            second.error
        );
        assert_eq!(second.assertions.len(), 1);
        assert!(
            second.assertions[0].passed,
            "state leaked: {:?}",
            second.assertions[0].error
        );
    }

    #[test]
    fn one_engine_runs_many_scripts_with_the_assertion_library() {
        let eng = RquickJsEngine::new();
        for round in 0..25 {
            let out = eng.run_script(
                "pm.test('deep equal', function () { pm.expect({a: [1, 2]}).to.eql({a: [1, 2]}); });",
                &HashMap::new(),
                &req(),
                None,
                &HttpConfig::default(),
            );
            assert!(out.error.is_none(), "round {round}: {:?}", out.error);
            assert!(out.assertions[0].passed, "round {round}");
        }
    }

    #[test]
    fn runs_script_and_captures_console_log() {
        let eng = RquickJsEngine::new();
        let out = eng.run_script(
            "console.log('hello', 42);",
            &HashMap::new(),
            &req(),
            None,
            &HttpConfig::default(),
        );
        assert!(out.error.is_none(), "unexpected error: {:?}", out.error);
        assert_eq!(out.logs, vec!["hello 42".to_string()]);
    }

    #[test]
    fn syntax_error_is_captured_not_panicked() {
        let eng = RquickJsEngine::new();
        let out = eng.run_script(
            "this is not js;;;{",
            &HashMap::new(),
            &req(),
            None,
            &HttpConfig::default(),
        );
        assert!(out.error.is_some());
    }

    // --- Task 4 helpers + tests ---

    fn resp() -> ResponseView {
        ResponseView {
            code: 201,
            status_text: "Created".into(),
            headers: vec![("content-type".into(), "application/json".into())],
            body: r#"{"id":7,"name":"x"}"#.into(),
            time_ms: 12,
        }
    }

    #[test]
    fn pm_response_postman_assertions() {
        let script = r#"
            pm.test("success", function () { pm.response.to.be.success; });
            pm.test("not ok", function () { pm.response.to.not.be.ok; });
            pm.test("not notFound", function () { pm.response.to.not.be.notFound; });
            pm.test("header", function () { pm.response.to.have.header('Content-Type'); });
            pm.test("header value", function () { pm.response.to.have.header('content-type', 'application/json'); });
            pm.test("body", function () { pm.response.to.have.body('{"id":7,"name":"x"}'); });
            pm.test("jsonBody", function () { pm.response.to.have.jsonBody(); });
            pm.test("plain ok still truthiness", function () { pm.expect(1).to.be.ok; });
            pm.test("FAILS ok", function () { pm.response.to.be.ok; });
            pm.test("FAILS missing header", function () { pm.response.to.have.header('x-nope'); });
        "#;
        let out = run(script, Some(&resp()));
        assert!(out.error.is_none(), "{:?}", out.error);
        let failed: Vec<&str> = out
            .assertions
            .iter()
            .filter(|a| !a.passed)
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(
            failed,
            vec!["FAILS ok", "FAILS missing header"],
            "{:?}",
            out.assertions
        );
    }

    #[test]
    fn json_schema_assertion_validates_and_reports() {
        let script = r##"
            var schema = {
              type: "object",
              required: ["id", "name"],
              properties: {
                id: { type: "integer", minimum: 1 },
                name: { type: "string", minLength: 1 },
                tags: { type: "array", items: { $ref: "#/definitions/tag" } }
              },
              additionalProperties: false,
              definitions: { tag: { type: "string", enum: ["a", "b"] } }
            };
            pm.test("response matches", function () { pm.response.to.have.jsonSchema(schema); });
            pm.test("value matches", function () {
              pm.expect({ id: 2, name: "n", tags: ["a"] }).to.have.jsonSchema(schema);
            });
            pm.test("array of objects", function () {
              pm.expect([{}, {}]).to.have.jsonSchema({ type: "array", items: { type: "object" } });
            });
            pm.test("negated", function () { pm.expect("x").to.not.have.jsonSchema({ type: "number" }); });
            pm.test("FAILS type", function () { pm.expect({ id: "2", name: "n" }).to.have.jsonSchema(schema); });
            pm.test("FAILS required", function () { pm.expect({ id: 2 }).to.have.jsonSchema(schema); });
            pm.test("FAILS extra", function () { pm.expect({ id: 2, name: "n", x: 1 }).to.have.jsonSchema(schema); });
            pm.test("FAILS enum", function () { pm.expect({ id: 2, name: "n", tags: ["z"] }).to.have.jsonSchema(schema); });
            pm.test("FAILS bad ref", function () { pm.expect(1).to.have.jsonSchema({ $ref: "#/nope" }); });
        "##;
        let out = run(script, Some(&resp()));
        assert!(out.error.is_none(), "{:?}", out.error);
        for a in &out.assertions {
            assert_eq!(a.passed, !a.name.starts_with("FAILS"), "{a:?}");
        }
        assert_eq!(out.assertions.len(), 9);
        let extra = out
            .assertions
            .iter()
            .find(|a| a.name == "FAILS extra")
            .unwrap();
        assert!(
            extra
                .error
                .as_deref()
                .unwrap_or("")
                .contains("should not have property x"),
            "{extra:?}"
        );
    }

    #[test]
    fn pm_response_surface() {
        let script = r#"
            pm.test("code", function () { pm.expect(pm.response.code).to.equal(201); });
            pm.test("status helper", function () { pm.response.to.have.status(201); });
            pm.test("json", function () { pm.expect(pm.response.json()).to.have.property('id', 7); });
            pm.test("text", function () { pm.expect(pm.response.text()).to.include('name'); });
            pm.test("time", function () { pm.expect(pm.response.responseTime).to.equal(12); });
            pm.test("header", function () {
                pm.expect(pm.response.headers.get('content-type')).to.include('json');
            });
        "#;
        let out = run(script, Some(&resp()));
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.assertions.len(), 6);
        assert!(
            out.assertions.iter().all(|a| a.passed),
            "{:?}",
            out.assertions
        );
    }

    #[test]
    fn pm_request_surface() {
        let r = RequestView {
            method: "POST".into(),
            url: "http://api/login".into(),
            headers: vec![("X-Token".into(), "abc".into())],
            body: Some("{}".into()),
            ..Default::default()
        };
        let out = RquickJsEngine::new().run_script(
            r#"pm.test("m", function () { pm.expect(pm.request.method).to.equal('POST'); });
               pm.test("u", function () { pm.expect(pm.request.url).to.include('login'); });"#,
            &HashMap::new(),
            &r,
            None,
            &HttpConfig::default(),
        );
        assert_eq!(out.assertions.len(), 2);
        assert!(
            out.assertions.iter().all(|a| a.passed),
            "{:?}",
            out.assertions
        );
    }

    // --- Task 3 tests ---

    #[test]
    fn pm_test_records_pass_and_fail() {
        let eng = RquickJsEngine::new();
        let script = r#"
            pm.test("passes", function () { /* no throw */ });
            pm.test("fails", function () { throw new Error("boom"); });
        "#;
        let out = eng.run_script(
            script,
            &HashMap::new(),
            &req(),
            None,
            &HttpConfig::default(),
        );
        assert!(out.error.is_none(), "script error: {:?}", out.error);
        assert_eq!(out.assertions.len(), 2);
        assert_eq!(out.assertions[0].name, "passes");
        assert!(out.assertions[0].passed);
        assert_eq!(out.assertions[1].name, "fails");
        assert!(!out.assertions[1].passed);
        assert_eq!(out.assertions[1].error.as_deref(), Some("boom"));
    }

    #[test]
    fn expect_subset_covers_real_corpus() {
        let script = r#"
            pm.test("equal", function () { pm.expect(1).to.equal(1); });
            pm.test("an array", function () { pm.expect([1,2]).to.be.an('array'); });
            pm.test("above", function () { pm.expect(5).to.be.above(0); });
            pm.test("property", function () { pm.expect({id:1}).to.have.property('id'); });
            pm.test("property value", function () { pm.expect({id:1}).to.have.property('id', 1); });
            pm.test("include", function () { pm.expect([1,2,3]).to.include(2); });
            pm.test("not", function () { pm.expect(1).to.not.equal(2); });
            pm.test("FAILS", function () { pm.expect(1).to.equal(2); });
        "#;
        let out = run(script, None);
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.assertions.len(), 8);
        for a in &out.assertions[..7] {
            assert!(a.passed, "{} should pass", a.name);
        }
        assert!(!out.assertions[7].passed);
    }

    // --- Task 5 tests ---

    #[test]
    fn pm_scope_get_returns_resolved_vars() {
        let vars = HashMap::from([("userId".to_string(), "99".to_string())]);
        let out = RquickJsEngine::new().run_script(
            r#"pm.test("get", function () { pm.expect(pm.collectionVariables.get('userId')).to.equal('99'); });
               pm.test("has", function () { pm.expect(pm.environment.has('userId')).to.equal(true); });
               pm.test("missing", function () { pm.expect(pm.variables.get('nope')).to.be.undefined; });"#,
            &vars, &req(), None, &HttpConfig::default());
        assert!(out.error.is_none(), "{:?}", out.error);
        assert!(
            out.assertions.iter().all(|a| a.passed),
            "{:?}",
            out.assertions
        );
    }

    #[test]
    fn pm_scope_set_unset_emits_mutations() {
        let out = run(
            r#"pm.collectionVariables.set('postId', '7');
               pm.environment.set('token', 'abc');
               pm.globals.set('g', '1');
               pm.variables.set('v', '2');
               pm.collectionVariables.unset('old');"#,
            None,
        );
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.mutations.len(), 5);
        let set_post = out.mutations.iter().any(|m| matches!(m,
            ScopeOp::Set { scope: Scope::Collection, key, value, .. } if key == "postId" && value == "7"));
        assert!(set_post);
        let unset = out.mutations.iter().any(|m| {
            matches!(m,
            ScopeOp::Unset { scope: Scope::Collection, key } if key == "old")
        });
        assert!(unset);
        let env_set = out.mutations.iter().any(|m| {
            matches!(m,
            ScopeOp::Set { scope: Scope::Environment, key, .. } if key == "token")
        });
        assert!(env_set);
    }

    // --- Task 7 tests ---

    #[test]
    fn pm_cookies_stub_present() {
        let out = run(
            r#"pm.test("no cookie", function () { pm.expect(pm.cookies.has('sid')).to.equal(false); });
               pm.test("get undef", function () { pm.expect(pm.cookies.get('sid')).to.be.undefined; });"#,
            None,
        );
        assert!(out.error.is_none(), "{:?}", out.error);
        assert!(
            out.assertions.iter().all(|a| a.passed),
            "{:?}",
            out.assertions
        );
    }

    // --- Task 8 tests ---

    #[test]
    fn require_shims_work() {
        let script = r#"
            var _ = require('lodash');
            var CryptoJS = require('crypto-js');
            var uuid = require('uuid');
            pm.test("lodash get", function () {
                pm.expect(_.get({a:{b:2}}, 'a.b')).to.equal(2);
            });
            pm.test("lodash isEmpty", function () {
                pm.expect(_.isEmpty([])).to.equal(true);
            });
            pm.test("crypto md5 hex length", function () {
                pm.expect(CryptoJS.MD5('abc').toString().length).to.equal(32);
            });
            pm.test("crypto md5 abc digest", function () {
                pm.expect(CryptoJS.MD5('abc').toString()).to.equal('900150983cd24fb0d6963f7d28e17f72');
            });
            pm.test("uuid v4 shape", function () {
                pm.expect(uuid.v4().length).to.equal(36);
            });
        "#;
        let out = run(script, None);
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.assertions.len(), 5);
        assert!(
            out.assertions.iter().all(|a| a.passed),
            "{:?}",
            out.assertions
        );
    }

    #[test]
    fn require_unknown_throws() {
        let out = run(r#"require('not-a-real-module');"#, None);
        assert!(out.error.is_some());
        assert!(out.error.as_ref().unwrap().contains("not-a-real-module"));
    }

    #[test]
    fn atob_btoa_available() {
        let out = run(
            r#"
            pm.test("btoa", function () { pm.expect(btoa('hello')).to.equal('aGVsbG8='); });
            pm.test("atob", function () { pm.expect(atob('aGVsbG8=')).to.equal('hello'); });
            pm.test("roundtrip", function () { pm.expect(atob(btoa('Golden!'))).to.equal('Golden!'); });
        "#,
            None,
        );
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.assertions.len(), 3);
        assert!(
            out.assertions.iter().all(|a| a.passed),
            "{:?}",
            out.assertions
        );
    }

    #[test]
    fn pm_info_and_iteration_data_exposed() {
        let mut data = HashMap::new();
        data.insert("userId".to_string(), "u-42".to_string());
        let view = RequestView {
            method: "GET".into(),
            url: "http://api/x".into(),
            name: "Login".into(),
            iteration: 2,
            iteration_count: 5,
            data,
            ..Default::default()
        };
        let out = RquickJsEngine::new().run_script(
            r#"
            pm.test("requestName", function () { pm.expect(pm.info.requestName).to.equal('Login'); });
            pm.test("iteration", function () { pm.expect(pm.info.iteration).to.equal(2); });
            pm.test("iterationCount", function () { pm.expect(pm.info.iterationCount).to.equal(5); });
            pm.test("iterationData", function () { pm.expect(pm.iterationData.get('userId')).to.equal('u-42'); });
            "#,
            &HashMap::new(),
            &view,
            None,
            &HttpConfig::default(),
        );
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.assertions.len(), 4);
        assert!(
            out.assertions.iter().all(|a| a.passed),
            "{:?}",
            out.assertions
        );
    }

    #[test]
    fn set_next_request_signal_captured() {
        assert_eq!(
            run(r#"pm.execution.setNextRequest('Step 2');"#, None).next_request,
            Some(Some("Step 2".to_string()))
        );
        assert_eq!(
            run(r#"postman.setNextRequest(null);"#, None).next_request,
            Some(None)
        );
        assert_eq!(run(r#"1 + 1;"#, None).next_request, None);
    }

    #[test]
    fn cryptojs_sha256_hmac_base64_and_md5() {
        let script = r#"
            var C = require('crypto-js');
            pm.test("sha256 hex", function () {
                pm.expect(C.SHA256('abc').toString())
                    .to.equal('ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad');
            });
            pm.test("sha256 base64", function () {
                pm.expect(C.SHA256('abc').toString(C.enc.Base64))
                    .to.equal('ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=');
            });
            pm.test("hmac-sha256 hex", function () {
                pm.expect(C.HmacSHA256('The quick brown fox jumps over the lazy dog', 'key').toString())
                    .to.equal('f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8');
            });
            pm.test("md5 still works", function () {
                pm.expect(C.MD5('abc').toString()).to.equal('900150983cd24fb0d6963f7d28e17f72');
            });
            pm.test("enc.Base64.stringify", function () {
                pm.expect(C.enc.Base64.stringify(C.SHA256('abc')))
                    .to.equal('ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=');
            });
        "#;
        let out = run(script, None);
        assert!(out.error.is_none(), "script error: {:?}", out.error);
        assert_eq!(out.assertions.len(), 5);
        assert!(
            out.assertions.iter().all(|a| a.passed),
            "failed: {:?}",
            out.assertions
                .iter()
                .filter(|a| !a.passed)
                .collect::<Vec<_>>()
        );
    }

    // --- Task 6 tests ---

    #[test]
    fn pm_send_request_resolves_callback_synchronously() {
        use httpmock::prelude::*;
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/sub");
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"{"v":5}"#);
        });
        let url = format!("{}/sub", server.base_url());
        let script = format!(
            r#"pm.sendRequest("{url}", function (err, res) {{
                 pm.test("sub ok", function () {{ pm.expect(res.code).to.equal(200); }});
                 pm.test("sub json", function () {{ pm.expect(res.json().v).to.equal(5); }});
               }});"#,
            url = url
        );
        let out = run(&script, None);
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.assertions.len(), 2);
        assert!(
            out.assertions.iter().all(|a| a.passed),
            "{:?}",
            out.assertions
        );
    }

    #[test]
    fn pm_send_request_forwards_object_headers() {
        use httpmock::prelude::*;
        let server = MockServer::start();
        // The mock only matches when the chained request carries the header.
        server.mock(|when, then| {
            when.method(POST).path("/chain").header("x-token", "secret");
            then.status(200).body(r#"{"ok":true}"#);
        });
        let url = format!("{}/chain", server.base_url());
        let script = format!(
            r#"pm.sendRequest(
                 {{ url: "{url}", method: "POST", header: {{ "X-Token": "secret" }} }},
                 function (err, res) {{
                   pm.test("no err", function () {{ pm.expect(err).to.be.null; }});
                   pm.test("header reached server", function () {{ pm.expect(res.code).to.equal(200); }});
                 }});"#,
            url = url
        );
        let out = run(&script, None);
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.assertions.len(), 2);
        assert!(
            out.assertions.iter().all(|a| a.passed),
            "{:?}",
            out.assertions
        );
    }

    #[test]
    fn pm_send_request_accepts_postman_body_objects() {
        use httpmock::prelude::*;
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(POST)
                .path("/raw")
                .header("content-type", "application/json")
                .body(r#"{"a":1}"#);
            then.status(200).body(r#"{"ok":true}"#);
        });
        server.mock(|when, then| {
            when.method(POST)
                .path("/form")
                .header("content-type", "application/x-www-form-urlencoded")
                .body("grant_type=client_credentials&scope=a%20b");
            then.status(200).body(r#"{"ok":true}"#);
        });
        let base = server.base_url();
        let script = format!(
            r#"pm.sendRequest(
                 {{ url: "{base}/raw", method: "POST",
                    header: {{ "Content-Type": "application/json" }},
                    body: {{ mode: "raw", raw: JSON.stringify({{ a: 1 }}) }} }},
                 function (err, res) {{
                   pm.test("raw body reached server", function () {{ pm.expect(res.code).to.equal(200); }});
                 }});
               pm.sendRequest(
                 {{ url: "{base}/form", method: "POST",
                    body: {{ mode: "urlencoded", urlencoded: [
                      {{ key: "grant_type", value: "client_credentials" }},
                      {{ key: "scope", value: "a b" }},
                      {{ key: "off", value: "x", disabled: true }}
                    ] }} }},
                 function (err, res) {{
                   pm.test("urlencoded body reached server", function () {{ pm.expect(res.code).to.equal(200); }});
                 }});"#,
            base = base
        );
        let out = run(&script, None);
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.assertions.len(), 2);
        assert!(
            out.assertions.iter().all(|a| a.passed),
            "{:?}",
            out.assertions
        );
    }

    #[test]
    fn pm_send_request_forwards_array_headers() {
        use httpmock::prelude::*;
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/arr").header("x-token", "secret");
            then.status(200).body(r#"{"ok":true}"#);
        });
        let url = format!("{}/arr", server.base_url());
        let script = format!(
            r#"pm.sendRequest(
                 {{ url: "{url}", method: "GET",
                    header: [{{ key: "X-Token", value: "secret" }}] }},
                 function (err, res) {{
                   pm.test("header reached server", function () {{ pm.expect(res.code).to.equal(200); }});
                 }});"#,
            url = url
        );
        let out = run(&script, None);
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.assertions.len(), 1);
        assert!(
            out.assertions.iter().all(|a| a.passed),
            "{:?}",
            out.assertions
        );
    }

    #[test]
    fn pm_send_request_array_headers_drop_disabled_and_empty_key() {
        use httpmock::prelude::*;
        let server = MockServer::start();
        // The mock matches only when the ENABLED header reached the server and the
        // disabled / empty-key entries were dropped before dispatch. The matcher
        // inspects the raw received headers (names arrive lowercased).
        server.mock(|when, then| {
            when.method(GET).path("/filtered").matches(|req| {
                let headers = req.headers.clone().unwrap_or_default();
                let has = |name: &str, val: &str| {
                    headers
                        .iter()
                        .any(|(k, v)| k.eq_ignore_ascii_case(name) && v == val)
                };
                let present =
                    |name: &str| headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
                has("x-token", "secret") && !present("x-disabled") && !has("", "orphan")
            });
            then.status(200).body(r#"{"ok":true}"#);
        });
        let url = format!("{}/filtered", server.base_url());
        let script = format!(
            r#"pm.sendRequest(
                 {{ url: "{url}", method: "GET",
                    header: [
                      {{ key: "X-Token", value: "secret" }},
                      {{ key: "X-Disabled", value: "nope", disabled: true }},
                      {{ key: "", value: "orphan" }}
                    ] }},
                 function (err, res) {{
                   pm.test("no err", function () {{ pm.expect(err).to.be.null; }});
                   pm.test("only enabled header reached server", function () {{ pm.expect(res.code).to.equal(200); }});
                 }});"#,
            url = url
        );
        let out = run(&script, None);
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.assertions.len(), 2);
        assert!(
            out.assertions.iter().all(|a| a.passed),
            "{:?}",
            out.assertions
        );
    }

    #[test]
    fn pm_send_request_substitutes_variables_in_url_and_headers() {
        use httpmock::prelude::*;
        let server = MockServer::start();
        // The mock only matches when {{path}} and {{token}} are resolved against
        // the active variable set before the sub-request is dispatched.
        server.mock(|when, then| {
            when.method(GET)
                .path("/token")
                .header("authorization", "Bearer abc123");
            then.status(200).body(r#"{"ok":true}"#);
        });
        let mut vars = HashMap::new();
        vars.insert("baseUrl".to_string(), server.base_url());
        vars.insert("path".to_string(), "token".to_string());
        vars.insert("token".to_string(), "abc123".to_string());
        let script = r#"pm.sendRequest(
                 { url: "{{baseUrl}}/{{path}}", method: "GET",
                   header: { "Authorization": "Bearer {{token}}" } },
                 function (err, res) {
                   pm.test("no err", function () { pm.expect(err).to.be.null; });
                   pm.test("vars resolved", function () { pm.expect(res.code).to.equal(200); });
                 });"#;
        let out =
            RquickJsEngine::new().run_script(script, &vars, &req(), None, &HttpConfig::default());
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.assertions.len(), 2);
        assert!(
            out.assertions.iter().all(|a| a.passed),
            "{:?}",
            out.assertions
        );
    }

    #[test]
    fn pm_send_request_status_is_reason_phrase() {
        use httpmock::prelude::*;
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/created");
            then.status(201).body(r#"{"ok":true}"#);
        });
        let url = format!("{}/created", server.base_url());
        // Postman contract: res.status is the reason phrase, res.code the number.
        let script = format!(
            r#"pm.sendRequest("{url}", function (err, res) {{
                 pm.test("status text", function () {{ pm.expect(res.status).to.equal('Created'); }});
                 pm.test("code number", function () {{ pm.expect(res.code).to.equal(201); }});
               }});"#,
            url = url
        );
        let out = run(&script, None);
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.assertions.len(), 2);
        assert!(
            out.assertions.iter().all(|a| a.passed),
            "{:?}",
            out.assertions
        );
    }
}
