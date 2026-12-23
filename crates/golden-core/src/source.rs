//! Ties each item of a loaded collection to its place in the file.

use std::collections::HashMap;

use crate::model::{Collection, Item, ItemSource};

pub fn annotate(collection: &mut Collection, raw: &str) {
    let lines = Scanner::new(raw).root_items();
    assign(&mut collection.item, &lines, "");
}

pub fn annotate_addresses(collection: &mut Collection) {
    assign(&mut collection.item, &[], "");
}

struct LineNode {
    line: u32,
    children: Vec<LineNode>,
}

fn assign(items: &mut [Item], lines: &[LineNode], prefix: &str) {
    let mut seen: HashMap<String, usize> = HashMap::new();
    for (index, item) in items.iter_mut().enumerate() {
        let count = seen.entry(item.name.clone()).or_insert(0);
        *count += 1;
        let own = if *count == 1 {
            item.name.clone()
        } else {
            format!("{}#{count}", item.name)
        };
        let address = if prefix.is_empty() {
            own
        } else {
            format!("{prefix}/{own}")
        };
        let node = lines.get(index);
        if let Some(children) = item.item.as_mut() {
            let child_lines = node.map(|n| n.children.as_slice()).unwrap_or(&[]);
            assign(children, child_lines, &address);
        }
        item.source = Some(ItemSource {
            address,
            line: node.map(|n| n.line),
        });
    }
}

struct Scanner<'a> {
    bytes: &'a [u8],
    position: usize,
    line: u32,
}

impl<'a> Scanner<'a> {
    fn new(raw: &'a str) -> Self {
        Scanner {
            bytes: raw.as_bytes(),
            position: 0,
            line: 1,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.position).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.position += 1;
        if byte == b'\n' {
            self.line += 1;
        }
        Some(byte)
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.advance();
        }
    }

    fn root_items(&mut self) -> Vec<LineNode> {
        self.skip_whitespace();
        if self.peek() != Some(b'{') {
            return Vec::new();
        }
        self.object_with_items().children
    }

    fn object_with_items(&mut self) -> LineNode {
        let mut node = LineNode {
            line: self.line,
            children: Vec::new(),
        };
        self.advance();
        loop {
            self.skip_whitespace();
            match self.peek() {
                Some(b'"') => {
                    let key = self.string();
                    self.skip_whitespace();
                    if self.peek() == Some(b':') {
                        self.advance();
                    }
                    self.skip_whitespace();
                    if key == "item" && self.peek() == Some(b'[') {
                        node.children = self.item_array();
                    } else {
                        self.skip_value();
                    }
                }
                Some(b'}') => {
                    self.advance();
                    return node;
                }
                Some(_) => {
                    self.advance();
                }
                None => return node,
            }
        }
    }

    fn item_array(&mut self) -> Vec<LineNode> {
        let mut nodes = Vec::new();
        self.advance();
        loop {
            self.skip_whitespace();
            match self.peek() {
                Some(b'{') => nodes.push(self.object_with_items()),
                Some(b']') => {
                    self.advance();
                    return nodes;
                }
                Some(b',') => {
                    self.advance();
                }
                Some(_) => self.skip_value(),
                None => return nodes,
            }
        }
    }

    fn string(&mut self) -> &'a str {
        self.advance();
        let start = self.position;
        loop {
            match self.advance() {
                Some(b'\\') => {
                    self.advance();
                }
                Some(b'"') => {
                    return std::str::from_utf8(&self.bytes[start..self.position - 1])
                        .unwrap_or("");
                }
                Some(_) => {}
                None => return "",
            }
        }
    }

    fn skip_value(&mut self) {
        match self.peek() {
            Some(b'"') => {
                self.string();
            }
            Some(b'{') | Some(b'[') => self.skip_nested(),
            _ => {
                while !matches!(self.peek(), Some(b',' | b'}' | b']') | None) {
                    self.advance();
                }
            }
        }
    }

    fn skip_nested(&mut self) {
        let mut depth = 0usize;
        loop {
            match self.peek() {
                Some(b'"') => {
                    self.string();
                }
                Some(b'{') | Some(b'[') => {
                    depth += 1;
                    self.advance();
                }
                Some(b'}') | Some(b']') => {
                    depth -= 1;
                    self.advance();
                    if depth == 0 {
                        return;
                    }
                }
                Some(_) => {
                    self.advance();
                }
                None => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn annotated(raw: &str) -> Collection {
        let mut collection: Collection = serde_json::from_str(raw).unwrap();
        annotate(&mut collection, raw);
        collection
    }

    #[test]
    fn items_get_their_line_and_a_unique_address() {
        let raw = r#"{
  "info": { "name": "C", "item": "not the tree" },
  "item": [
    { "name": "get", "request": { "method": "GET", "url": "https://x/1" } },
    {
      "name": "Users",
      "event": [{ "listen": "test", "script": { "exec": ["var item = [{ }];"] } }],
      "item": [
        { "name": "get", "request": { "method": "GET", "url": "https://x/2" },
          "response": [{ "name": "saved", "item": [] }] },
        { "name": "get", "request": { "method": "GET", "url": "https://x/3" } }
      ]
    }
  ]
}"#;
        let collection = annotated(raw);
        let source = |item: &Item| item.source.clone().unwrap();
        assert_eq!(source(&collection.item[0]).address, "get");
        assert_eq!(source(&collection.item[0]).line, Some(4));
        let users = &collection.item[1];
        assert_eq!(source(users).line, Some(5));
        let children = users.item.as_ref().unwrap();
        assert_eq!(source(&children[0]).address, "Users/get");
        assert_eq!(source(&children[0]).line, Some(9));
        assert_eq!(source(&children[1]).address, "Users/get#2");
        assert_eq!(source(&children[1]).line, Some(11));
    }

    #[test]
    fn one_line_files_and_escaped_quotes_do_not_confuse_the_scan() {
        let raw = r#"{"info":{"name":"a \" b"},"item":[{"name":"q\"x","request":{"method":"GET","url":"u"}}]}"#;
        let collection = annotated(raw);
        let source = collection.item[0].source.clone().unwrap();
        assert_eq!(source.line, Some(1));
        assert_eq!(source.address, "q\"x");
    }

    #[test]
    fn addresses_work_without_a_file() {
        let mut collection: Collection = serde_json::from_str(
            r#"{"info":{"name":"C"},"item":[{"name":"F","item":[{"name":"r","request":{"method":"GET","url":"u"}}]}]}"#,
        )
        .unwrap();
        annotate_addresses(&mut collection);
        let folder = &collection.item[0];
        let child = &folder.item.as_ref().unwrap()[0];
        assert_eq!(child.source.as_ref().unwrap().address, "F/r");
        assert_eq!(child.source.as_ref().unwrap().line, None);
    }
}
