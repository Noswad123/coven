//! Independent test JSON scanner: retain lexical integers/floats and raw spans.
//! Never use the production JSON encoder to construct a reference digest.
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub enum Kind {
    Object(BTreeMap<String, Node>),
    Array(Vec<Node>),
    String(String),
    Number(String),
    Bool(bool),
    Null,
}
#[derive(Clone, Debug)]
pub struct Node {
    pub start: usize,
    pub end: usize,
    pub kind: Kind,
}

impl Node {
    pub fn parse(raw: &[u8]) -> Self {
        fn space(raw: &[u8], at: &mut usize) {
            while raw
                .get(*at)
                .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
            {
                *at += 1;
            }
        }
        fn string(raw: &[u8], at: &mut usize) -> String {
            let start = *at;
            assert_eq!(raw[*at], b'"');
            *at += 1;
            loop {
                match raw[*at] {
                    b'\\' => *at += 2,
                    b'"' => {
                        *at += 1;
                        break;
                    }
                    byte => {
                        assert!(byte >= 32);
                        *at += 1;
                    }
                }
            }
            serde_json::from_slice(&raw[start..*at]).unwrap()
        }
        fn value(raw: &[u8], at: &mut usize, depth: usize) -> Node {
            assert!(depth < 256);
            space(raw, at);
            let start = *at;
            let kind = match raw[*at] {
                b'{' => {
                    *at += 1;
                    space(raw, at);
                    let mut fields = BTreeMap::new();
                    if raw[*at] != b'}' {
                        loop {
                            space(raw, at);
                            let key = string(raw, at);
                            space(raw, at);
                            assert_eq!(raw[*at], b':');
                            *at += 1;
                            // Python's legacy snapshot parser keeps the last key;
                            // retain the entire raw input while matching that view.
                            fields.insert(key, value(raw, at, depth + 1));
                            space(raw, at);
                            if raw[*at] == b'}' {
                                break;
                            }
                            assert_eq!(raw[*at], b',');
                            *at += 1;
                        }
                    }
                    *at += 1;
                    Kind::Object(fields)
                }
                b'[' => {
                    *at += 1;
                    space(raw, at);
                    let mut items = Vec::new();
                    if raw[*at] != b']' {
                        loop {
                            items.push(value(raw, at, depth + 1));
                            space(raw, at);
                            if raw[*at] == b']' {
                                break;
                            }
                            assert_eq!(raw[*at], b',');
                            *at += 1;
                        }
                    }
                    *at += 1;
                    Kind::Array(items)
                }
                b'"' => Kind::String(string(raw, at)),
                b't' => {
                    assert_eq!(&raw[*at..*at + 4], b"true");
                    *at += 4;
                    Kind::Bool(true)
                }
                b'f' => {
                    assert_eq!(&raw[*at..*at + 5], b"false");
                    *at += 5;
                    Kind::Bool(false)
                }
                b'n' => {
                    assert_eq!(&raw[*at..*at + 4], b"null");
                    *at += 4;
                    Kind::Null
                }
                _ => {
                    while raw.get(*at).is_some_and(|b| {
                        matches!(b, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
                    }) {
                        *at += 1;
                    }
                    assert!(*at > start);
                    let token = std::str::from_utf8(&raw[start..*at]).unwrap().to_owned();
                    let bytes = token.as_bytes();
                    let mut i = usize::from(bytes[0] == b'-');
                    assert!(i < bytes.len());
                    if bytes[i] == b'0' {
                        i += 1;
                    } else {
                        assert!((b'1'..=b'9').contains(&bytes[i]));
                        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                            i += 1;
                        }
                    }
                    if bytes.get(i) == Some(&b'.') {
                        i += 1;
                        let begin = i;
                        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                            i += 1;
                        }
                        assert!(i > begin);
                    }
                    if matches!(bytes.get(i), Some(b'e' | b'E')) {
                        i += 1;
                        if matches!(bytes.get(i), Some(b'+' | b'-')) {
                            i += 1;
                        }
                        let begin = i;
                        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                            i += 1;
                        }
                        assert!(i > begin);
                    }
                    assert_eq!(i, bytes.len());
                    if token.contains(['.', 'e', 'E']) {
                        assert!(token.parse::<f64>().unwrap().is_finite());
                    } else {
                        assert!(
                            token
                                .strip_prefix('-')
                                .unwrap_or(&token)
                                .bytes()
                                .all(|b| b.is_ascii_digit())
                        );
                    }
                    Kind::Number(token)
                }
            };
            Node {
                start,
                end: *at,
                kind,
            }
        }
        let mut at = 0;
        let node = value(raw, &mut at, 0);
        space(raw, &mut at);
        assert_eq!(at, raw.len());
        node
    }
    pub fn get(&self, key: &str) -> &Node {
        self.optional(key)
            .unwrap_or_else(|| panic!("missing reference field {key}"))
    }
    pub fn optional(&self, key: &str) -> Option<&Node> {
        match &self.kind {
            Kind::Object(fields) => fields.get(key),
            _ => None,
        }
    }
    pub fn text(&self) -> &str {
        match &self.kind {
            Kind::String(text) => text,
            _ => panic!("expected string"),
        }
    }
    pub fn items(&self) -> &[Node] {
        match &self.kind {
            Kind::Array(items) => items,
            _ => panic!("expected array"),
        }
    }
    pub fn integer(&self) -> u64 {
        match &self.kind {
            Kind::Number(text) => text.parse().unwrap(),
            _ => panic!("expected integer"),
        }
    }
    pub fn boolean(&self) -> bool {
        match self.kind {
            Kind::Bool(value) => value,
            _ => panic!("expected bool"),
        }
    }
    pub fn equal(&self, other: &Node) -> bool {
        match (&self.kind, &other.kind) {
            (Kind::Object(a), Kind::Object(b)) => {
                a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|o| v.equal(o)))
            }
            (Kind::Array(a), Kind::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.equal(b))
            }
            (Kind::String(a), Kind::String(b)) => a == b,
            (Kind::Number(a), Kind::Number(b)) => {
                let float = |s: &str| s.contains(['.', 'e', 'E']);
                if float(a) != float(b) {
                    false
                } else if float(a) {
                    a.parse::<f64>().unwrap().to_bits() == b.parse::<f64>().unwrap().to_bits()
                } else {
                    a.strip_prefix("-0")
                        .filter(|s| s.is_empty())
                        .map_or(a.as_str(), |_| "0")
                        == b.strip_prefix("-0")
                            .filter(|s| s.is_empty())
                            .map_or(b.as_str(), |_| "0")
                }
            }
            (Kind::Bool(a), Kind::Bool(b)) => a == b,
            (Kind::Null, Kind::Null) => true,
            _ => false,
        }
    }
}

pub fn edits(raw: &[u8], mut changes: Vec<(usize, usize, Vec<u8>)>) -> Vec<u8> {
    changes.sort_by_key(|v| v.0);
    let mut result = Vec::new();
    let mut at = 0;
    for (start, end, value) in changes {
        assert!(start >= at && end <= raw.len());
        result.extend_from_slice(&raw[at..start]);
        result.extend_from_slice(&value);
        at = end;
    }
    result.extend_from_slice(&raw[at..]);
    result
}

pub fn substitute(raw: &[u8], map: &BTreeMap<String, String>) -> Vec<u8> {
    if map.iter().all(|(a, b)| a == b) {
        return raw.to_vec();
    }
    let root = Node::parse(raw);
    fn visit(
        node: &Node,
        field: &str,
        map: &BTreeMap<String, String>,
        changes: &mut Vec<(usize, usize, Vec<u8>)>,
    ) {
        match &node.kind {
            Kind::Object(fields) => {
                for (key, node) in fields {
                    visit(node, key, map, changes);
                }
            }
            Kind::Array(items) => {
                for node in items {
                    visit(node, field, map, changes);
                }
            }
            Kind::String(old) => {
                if let Some(new) = map.get(old).filter(|new| *new != old) {
                    assert!(
                        [
                            "created_at",
                            "updated_at",
                            "ts",
                            "event_id",
                            "mutation_id",
                            "before_revision",
                            "after_revision",
                            "current_revision",
                            "revision",
                            "expected_revision",
                            "observed_revision",
                            "source_revision",
                            "task_source_revision",
                            "previous_digest",
                            "frame_digest",
                            "baseline_digest",
                            "manifest_digest",
                            "head_digest",
                            "sha256"
                        ]
                        .contains(&field),
                        "binding escaped a declared metadata/hash slot: {field}"
                    );
                    changes.push((node.start, node.end, serde_json::to_vec(new).unwrap()));
                }
            }
            _ => (),
        }
    }
    let mut changes = Vec::new();
    visit(&root, "", map, &mut changes);
    edits(raw, changes)
}

pub fn semantic(pattern: &str, text: &str) -> bool {
    fn prefix(pattern: &[u8], text: &[u8]) -> bool {
        if pattern.is_empty() {
            return true;
        }
        let fits = !text.is_empty() && (pattern[0] == b'.' || pattern[0] == text[0]);
        match pattern.get(1) {
            Some(b'*') => prefix(&pattern[2..], text) || (fits && prefix(pattern, &text[1..])),
            Some(b'?') => {
                prefix(&pattern[2..], text) || (fits && prefix(&pattern[2..], &text[1..]))
            }
            _ => fits && prefix(&pattern[1..], &text[1..]),
        }
    }
    let text = text.to_lowercase();
    pattern.split('|').any(|p| {
        (0..=text.len()).any(|i| prefix(p.to_lowercase().as_bytes(), &text.as_bytes()[i..]))
    })
}
