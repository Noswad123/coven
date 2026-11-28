//! Reconstructible historical contracts and live, Python-free authoring flows.
//! Hash repair below is expected-side only and uses an independent JSON encoder.
use base64::{Engine, engine::general_purpose::STANDARD};
use coven::values::{self, Number, Profile, Value};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::Read,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const PIN: &str = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252";
const ROOT: &str = "${LIFECYCLE_ROOT}";
const CONTROL: &str = "state/execution/control.json";
const HISTORICAL_INIT_PRODUCER: &str =
    "/home/jdawson/.cache/agent-test-runs/lifecycle-owned.hUbbemv8/archive/bin/coven";

trait FsContext<T> {
    #[track_caller]
    fn at(self, path: impl AsRef<Path>) -> T;
}

impl<T> FsContext<T> for std::io::Result<T> {
    #[track_caller]
    fn at(self, path: impl AsRef<Path>) -> T {
        match self {
            Ok(value) => value,
            Err(error) => panic!(
                "filesystem operation at {}: {error}",
                path.as_ref().display()
            ),
        }
    }
}

fn sha(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}
fn parse(raw: &[u8]) -> Value {
    values::parse(raw, Profile::Authority).unwrap()
}
fn field<'a>(v: &'a Value, key: &str) -> &'a Value {
    v.as_object().unwrap().get(key).unwrap()
}
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    field(v, key).as_str().unwrap()
}

// Independent of the production canonical encoder/revision implementation.
fn quote(s: &str, ascii: bool) -> Vec<u8> {
    let mut out = vec![b'"'];
    for c in s.chars() {
        match c {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\u{8}' => out.extend_from_slice(b"\\b"),
            '\u{c}' => out.extend_from_slice(b"\\f"),
            c if (' '..='~').contains(&c) => out.push(c as u8),
            c if !ascii && c >= ' ' => {
                let mut bytes = [0; 4];
                out.extend_from_slice(c.encode_utf8(&mut bytes).as_bytes());
            }
            c => {
                let mut units = [0; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.extend_from_slice(format!("\\u{unit:04x}").as_bytes());
                }
            }
        }
    }
    out.push(b'"');
    out
}

fn canonical(v: &Value) -> Vec<u8> {
    match v {
        Value::Null => b"null".to_vec(),
        Value::Bool(v) => {
            if *v {
                b"true".to_vec()
            } else {
                b"false".to_vec()
            }
        }
        Value::String(v) => quote(v, false),
        Value::Number(Number::Integer(v)) => v.as_str().as_bytes().to_vec(),
        Value::Number(Number::Float(v)) => {
            let mut buffer = ryu::Buffer::new();
            let raw = buffer.format(v.value());
            assert!(
                !raw.contains('e'),
                "this corpus contains only literal 1.0 and -0.0 floats"
            );
            raw.as_bytes().to_vec()
        }
        Value::Array(v) => {
            let mut out = vec![b'['];
            for (i, value) in v.iter().enumerate() {
                if i != 0 {
                    out.push(b',');
                }
                out.extend(canonical(value));
            }
            out.push(b']');
            out
        }
        Value::Object(v) => {
            let mut entries = v.entries().iter().collect::<Vec<_>>();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let mut out = vec![b'{'];
            for (i, (key, value)) in entries.into_iter().enumerate() {
                if i != 0 {
                    out.push(b',');
                }
                out.extend(quote(key, false));
                out.push(b':');
                out.extend(canonical(value));
            }
            out.push(b'}');
            out
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Segment {
    Literal { literal: String },
    Repeat { repeat: String, count: usize },
}
#[derive(Deserialize)]
struct Blob {
    bytes: usize,
    segments: Vec<Segment>,
}
#[derive(Clone, Deserialize)]
struct Node {
    path: PathBuf,
    mode: u32,
    kind: String,
    blob: Option<String>,
}
#[derive(Deserialize)]
struct Selected {
    path: PathBuf,
    blob: Option<String>,
}
#[derive(Clone, Deserialize)]
struct Slot {
    path: Vec<serde_json::Value>,
    historical: String,
    kind: String,
    #[serde(default)]
    file: String,
}
#[derive(Deserialize)]
struct Case {
    id: String,
    argv: Vec<String>,
    workspace: PathBuf,
    category: String,
    code: i32,
    mutation: bool,
    profile: Option<String>,
    diagnostic: Option<String>,
    before: Vec<Node>,
    after: Vec<Node>,
    selected: Vec<Selected>,
    stdout: String,
    stderr: String,
    metadata_slots: Vec<Slot>,
    external_metadata: Vec<Slot>,
    caller: serde_json::Value,
}
#[derive(Deserialize)]
struct Races {
    template: Vec<Node>,
    document: String,
    revision: String,
    scenarios: Vec<String>,
}
#[derive(Deserialize)]
struct Growth {
    argv: Vec<String>,
    workspace: PathBuf,
    before: Vec<Node>,
    after: Vec<Node>,
    stdout: String,
    stderr: String,
    code: i32,
    intent: String,
}
#[derive(Deserialize)]
struct Corpus {
    schema_version: u32,
    historical_commit: String,
    cases: Vec<Case>,
    blobs: BTreeMap<String, Blob>,
    races: Races,
    growth: Growth,
    summary: serde_json::Value,
    summary_stdout: String,
}

fn safe(path: &Path) {
    assert!(
        path.components()
            .all(|v| matches!(v, Component::Normal(_) | Component::CurDir))
    );
}

impl Corpus {
    fn bytes(&self, key: &str, root: &Path) -> Vec<u8> {
        let blob = &self.blobs[key];
        assert!(blob.bytes <= 32 * 1024 * 1024);
        let mut raw = Vec::with_capacity(blob.bytes);
        for segment in &blob.segments {
            match segment {
                Segment::Literal { literal } => raw.extend(STANDARD.decode(literal).unwrap()),
                Segment::Repeat { repeat, count } => {
                    let unit = STANDARD.decode(repeat).unwrap();
                    assert!(!unit.is_empty());
                    assert!(
                        unit.len().checked_mul(*count).unwrap()
                            <= blob.bytes.saturating_sub(raw.len())
                    );
                    raw.extend(unit.repeat(*count));
                }
            }
        }
        assert_eq!(raw.len(), blob.bytes);
        assert_eq!(sha(&raw), key);
        replace_bytes(&raw, ROOT.as_bytes(), root.as_os_str().as_bytes())
    }

    fn install(&self, nodes: &[Node], root: &Path, bindings: &Bindings) {
        assert!(!root.exists());
        for node in nodes {
            safe(&node.path);
            // The captured root is ".". mkdir(root/.) cannot create an absent
            // root, so discard CurDir just as exact_tree does for its inventory.
            let relative = PathBuf::from(bindings.string(node.path.to_str().unwrap()));
            let relative = relative
                .components()
                .filter(|part| !matches!(part, Component::CurDir))
                .collect::<PathBuf>();
            let path = root.join(relative);
            match node.kind.as_str() {
                "directory" => fs::create_dir(&path).at(&path),
                "file" => fs::write(
                    &path,
                    self.bytes(node.blob.as_ref().unwrap(), bindings.root.as_path()),
                )
                .at(&path),
                other => panic!("unexpected fixture kind {other}"),
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(node.mode)).at(&path);
        }
    }

    fn load() -> Self {
        let raw = include_bytes!("../retirement/fixtures/integration_execution_lifecycle.json");
        assert_eq!(
            sha(raw),
            "7202ccc61aa44d796978158dd8fcd50b16b2d42074da07303f119e32a8ba3917"
        );
        let proof = include_bytes!(
            "../retirement/fixtures/integration_execution_lifecycle_provenance.json"
        );
        assert_eq!(
            sha(proof),
            "2cfbdfb239daa664cbd4b77bf54462cec2d3b4bae104e628943b26c3d142c54c"
        );
        let provenance: serde_json::Value = serde_json::from_slice(proof).unwrap();
        assert_eq!(provenance["historical_commit"], PIN);
        assert_eq!(provenance["corpus_sha256"], sha(raw));
        assert_eq!(provenance["complete_capture_byte_equal"], true);
        assert_eq!(provenance["repeats"], 2);
        assert_eq!(
            provenance["capture_tool_sha256"],
            sha(include_bytes!(
                "../../tools/freeze_integration_lifecycle.py"
            ))
        );
        let source = provenance["source_sha256"].as_object().unwrap();
        assert_eq!(
            source["runner/coven.py"],
            "b245ba00b0881b897266bfc4c9142c8086dda172c8ccef619b5d2958adfd4a87"
        );
        assert_eq!(
            source["tests/_execution_lifecycle_parity.py"],
            "be614c7dd54e32f2c9de2f28db668139a26e09c06e576d5a9a42e6855e54de8e"
        );
        assert_eq!(
            source["src/init.rs"],
            "c19f3d4c66626104d27492fcba457a160e5558ad3c1538c98ff93952d0bc37e2"
        );
        assert_eq!(
            source["src/workspace_assets.rs"],
            "2c7a8a23175fc92032e3c6b42247e989117ba85e5b076a39e6c95ed0c0f225fc"
        );
        assert_eq!(
            source
                .keys()
                .filter(|p| p.starts_with("runner/") && p.ends_with(".py"))
                .count(),
            25
        );
        for name in [
            "_execution_lifecycle_parity",
            "_execution_maintenance_parity",
            "_execution_inspection_parity",
            "_execution_parity",
        ] {
            assert!(source.contains_key(&format!("tests/{name}.py")));
        }
        let inventory =
            include_bytes!("../retirement/fixtures/integration_execution_inventory.json");
        assert_eq!(provenance["inventory_sha256"], sha(inventory));
        let inventory: serde_json::Value = serde_json::from_slice(inventory).unwrap();
        assert_eq!(provenance["source_sha256"], inventory["source_sha256"]);
        let original = inventory["captures"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["driver"] == "_execution_lifecycle_parity.py")
            .unwrap();
        let original = &original["repeats"][0];
        let corpus: Self = serde_json::from_slice(raw).unwrap();
        assert_eq!(corpus.schema_version, 1);
        assert_eq!(corpus.historical_commit, PIN);
        assert_eq!(corpus.cases.len(), 127);
        assert_eq!(original["calls"].as_array().unwrap().len(), 127);
        assert_eq!(corpus.summary, original["summary"]);
        assert_eq!(corpus.summary["cases"], 140);
        for (i, row) in corpus.cases.iter().enumerate() {
            assert_eq!(row.id, format!("{:03}", i + 1));
            assert_eq!(provenance["case_ids"][i], row.id);
            let old = &original["calls"][i];
            assert_eq!(old["ordinal"], i + 1);
            assert_eq!(old["category"], row.category);
            assert_eq!(old["code"], row.code);
            assert_eq!(old["mutation"], row.mutation);
            assert_eq!(old["caller"]["function"], row.caller["function"]);
            assert_eq!(old["caller"]["line"], row.caller["line"]);
            let original_args = old["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| {
                    if let Some(text) = arg.as_str() {
                        text.to_owned()
                    } else {
                        assert!(arg["temporary_root"].is_string());
                        let relative = arg["relative"].as_str().unwrap();
                        if relative.is_empty() {
                            ROOT.to_owned()
                        } else {
                            format!("{ROOT}/{relative}")
                        }
                    }
                })
                .collect::<Vec<_>>();
            assert_eq!(row.argv, original_args, "original ordered argv identity");
            assert!(row.profile.is_none());
            for repeat in provenance["raw_bindings"].as_array().unwrap() {
                let raw_root = Path::new(repeat["root"].as_str().unwrap());
                assert_eq!(
                    repeat["stdout"][i],
                    sha(&corpus.bytes(&row.stdout, raw_root)),
                    "literal raw historical stdout hash"
                );
            }
        }
        assert_eq!(
            sha(&corpus.bytes(&corpus.summary_stdout, Path::new("/unused-root"))),
            original["summary_stdout_sha256"].as_str().unwrap()
        );
        for repeat in provenance["raw_bindings"].as_array().unwrap() {
            let raw_root = Path::new(repeat["root"].as_str().unwrap());
            assert_eq!(
                repeat["blobs"].as_object().unwrap().len(),
                corpus.blobs.len()
            );
            for key in corpus.blobs.keys() {
                assert_eq!(
                    repeat["blobs"][key],
                    sha(&corpus.bytes(key, raw_root)),
                    "literal complete historical input/output bytes"
                );
            }
            for observation in repeat["protocol"].as_array().unwrap() {
                for stream in ["stdout", "stderr"] {
                    let key = observation[stream].as_str().unwrap();
                    assert_eq!(
                        observation[format!("{stream}_sha256").as_str()],
                        sha(&corpus.bytes(key, raw_root))
                    );
                }
            }
        }
        rewrite_corpus_guards(&corpus, &provenance);
        corpus
    }
}

fn replace_bytes(raw: &[u8], old: &[u8], new: &[u8]) -> Vec<u8> {
    assert!(!old.is_empty());
    let mut out = Vec::new();
    let mut offset = 0;
    while offset < raw.len() {
        if raw[offset..].starts_with(old) {
            out.extend_from_slice(new);
            offset += old.len();
        } else {
            out.push(raw[offset]);
            offset += 1;
        }
    }
    out
}

#[derive(Default)]
struct Bindings {
    root: PathBuf,
    strings: BTreeMap<String, String>,
    clock: Option<(String, String)>,
    task_clocks: BTreeMap<String, String>,
    file_clocks: BTreeMap<(String, Vec<String>), String>,
    last_history: Option<usize>,
}

#[derive(Clone, Copy)]
struct RewriteContext<'a> {
    row: &'a str,
    file: &'a str,
    raw: &'a [u8],
    base: usize,
}

impl RewriteContext<'_> {
    #[track_caller]
    fn fail(self, local: usize, message: &str) -> ! {
        let offset = (self.base + local).min(self.raw.len());
        let start = offset.saturating_sub(60);
        let end = self.raw.len().min(offset + 100);
        panic!(
            "rewrite row {} file {:?} offset {offset}/{}: {message}; context {:?}",
            self.row,
            self.file,
            self.raw.len(),
            String::from_utf8_lossy(&self.raw[start..end])
        );
    }

    fn byte(self, raw: &[u8], offset: usize) -> u8 {
        raw.get(offset)
            .copied()
            .unwrap_or_else(|| self.fail(offset, "unexpected end of JSON"))
    }
}

impl Bindings {
    fn string(&self, raw: &str) -> String {
        let mut value = raw.replace(ROOT, self.root.to_str().unwrap());
        // Keys are full captured UUIDs/digests, not generic UUID/time patterns.
        for (old, new) in &self.strings {
            value = value.replace(old, new);
        }
        value
    }

    fn slot(&mut self, slot: &Slot, actual: &Value) {
        let mut value = actual;
        for part in &slot.path {
            value = if let Some(key) = part.as_str() {
                field(value, key)
            } else {
                &value.as_array().unwrap()[part.as_u64().unwrap() as usize]
            };
        }
        let value = value
            .as_str()
            .expect("dynamic slot retains its historical string type");
        match slot.kind.as_str() {
            "uuid" | "uuid-hyphenated" => {
                let length = if slot.kind == "uuid" { 32 } else { 36 };
                assert_eq!(slot.historical.len(), length);
                assert_eq!(value.len(), length);
                if length == 36 {
                    for (index, byte) in value.bytes().enumerate() {
                        assert_eq!(byte == b'-', [8, 13, 18, 23].contains(&index));
                    }
                }
                let compact = value.replace('-', "");
                assert_eq!(compact.len(), 32);
                assert!(
                    compact
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                );
                if let Some(previous) = self
                    .strings
                    .insert(slot.historical.clone(), value.to_owned())
                {
                    assert_eq!(previous, value);
                }
            }
            "clock" => {
                // Python datetime.fromisoformat(...).isoformat() is the
                // original metadata-binding contract, not arbitrary prose.
                assert!([25, 32].contains(&value.len()));
                assert_eq!(value.as_bytes()[4], b'-');
                assert_eq!(value.as_bytes()[7], b'-');
                assert_eq!(value.as_bytes()[10], b'T');
                assert_eq!(value.as_bytes()[13], b':');
                assert_eq!(value.as_bytes()[16], b':');
                assert!(value.ends_with("+00:00"));
                for index in [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18] {
                    assert!(value.as_bytes()[index].is_ascii_digit());
                }
                if value.len() == 32 {
                    assert_eq!(value.as_bytes()[19], b'.');
                    assert!(value.as_bytes()[20..26].iter().all(u8::is_ascii_digit));
                }
                if slot.file.is_empty() {
                    let binding = (slot.historical.clone(), value.to_owned());
                    if let Some(previous) = self.clock.replace(binding.clone()) {
                        assert_eq!(previous, binding);
                    }
                } else {
                    let path = slot
                        .path
                        .iter()
                        .map(|v| {
                            v.as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| v.as_u64().unwrap().to_string())
                        })
                        .collect::<Vec<_>>();
                    self.file_clocks
                        .insert((slot.file.clone(), path), value.to_owned());
                    if slot.file == "state/tasks.json" {
                        let key = slot.path.last().unwrap().as_str().unwrap();
                        self.task_clocks.insert(key.to_owned(), value.to_owned());
                    }
                    if slot.file == "logs/events.jsonl"
                        && slot.path.len() == 3
                        && slot.path[1] == "task"
                    {
                        let key = slot.path[2].as_str().unwrap();
                        assert_eq!(
                            self.task_clocks.get(key).unwrap(),
                            value,
                            "event task clock must be the same frozen task clock"
                        );
                    }
                }
            }
            other => panic!("unexpected binding {other}"),
        }
    }

    // Replace JSON string tokens at typed slots, preserving every other byte,
    // including original indentation, newline count, integers and signed zero.
    // `output` selects JSON stdout, not human init output. Paths declare the
    // other JSON contracts; a leading '[' or '{' never selects the grammar.
    fn rewrite(&self, raw: &[u8], output: bool, file: &str, row: &str) -> Vec<u8> {
        fn whitespace(raw: &[u8], offset: &mut usize, out: &mut Vec<u8>) {
            while *offset < raw.len() && b" \t\r\n".contains(&raw[*offset]) {
                out.push(raw[*offset]);
                *offset += 1;
            }
        }
        fn string(
            raw: &[u8],
            offset: &mut usize,
            context: RewriteContext<'_>,
        ) -> (String, Vec<u8>) {
            let start = *offset;
            if context.byte(raw, *offset) != b'"' {
                context.fail(*offset, "expected JSON string");
            }
            *offset += 1;
            loop {
                match context.byte(raw, *offset) {
                    b'\\' => match context.byte(raw, *offset + 1) {
                        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => *offset += 2,
                        b'u' => {
                            for index in *offset + 2..*offset + 6 {
                                if !context.byte(raw, index).is_ascii_hexdigit() {
                                    context.fail(index, "invalid JSON Unicode escape");
                                }
                            }
                            *offset += 6;
                        }
                        _ => context.fail(*offset, "invalid JSON escape"),
                    },
                    b'"' => {
                        *offset += 1;
                        break;
                    }
                    0..=31 => context.fail(*offset, "unescaped JSON control byte"),
                    _ => *offset += 1,
                }
            }
            (
                serde_json::from_slice(&raw[start..*offset]).unwrap_or_else(|error| {
                    context.fail(start, &format!("invalid JSON string: {error}"))
                }),
                raw[start..*offset].to_vec(),
            )
        }
        fn visit(
            b: &Bindings,
            raw: &[u8],
            offset: &mut usize,
            path: &mut Vec<String>,
            out: &mut Vec<u8>,
            output: bool,
            context: RewriteContext<'_>,
        ) {
            if path.len() > 65 {
                context.fail(*offset, "JSON nesting exceeds the fixture profile");
            }
            whitespace(raw, offset, out);
            match context.byte(raw, *offset) {
                b'{' => {
                    out.push(b'{');
                    *offset += 1;
                    whitespace(raw, offset, out);
                    let mut keys = BTreeSet::new();
                    if context.byte(raw, *offset) != b'}' {
                        loop {
                            let (key, token) = string(raw, offset, context);
                            if !keys.insert(key.clone()) {
                                context.fail(*offset, "duplicate JSON object key");
                            }
                            out.extend(token);
                            whitespace(raw, offset, out);
                            if context.byte(raw, *offset) != b':' {
                                context.fail(*offset, "expected JSON colon");
                            }
                            out.push(b':');
                            *offset += 1;
                            path.push(key);
                            visit(b, raw, offset, path, out, output, context);
                            path.pop();
                            whitespace(raw, offset, out);
                            match context.byte(raw, *offset) {
                                b',' => {
                                    out.push(b',');
                                    *offset += 1;
                                    whitespace(raw, offset, out);
                                }
                                b'}' => break,
                                _ => context.fail(*offset, "expected JSON comma or closing object"),
                            }
                        }
                    }
                    out.push(b'}');
                    *offset += 1;
                }
                b'[' => {
                    out.push(b'[');
                    *offset += 1;
                    whitespace(raw, offset, out);
                    let mut index = 0;
                    if context.byte(raw, *offset) != b']' {
                        loop {
                            path.push(index.to_string());
                            visit(b, raw, offset, path, out, output, context);
                            path.pop();
                            index += 1;
                            whitespace(raw, offset, out);
                            match context.byte(raw, *offset) {
                                b',' => {
                                    out.push(b',');
                                    *offset += 1;
                                    whitespace(raw, offset, out);
                                }
                                b']' => break,
                                _ => context.fail(*offset, "expected JSON comma or closing array"),
                            }
                        }
                    }
                    out.push(b']');
                    *offset += 1;
                }
                b'"' => {
                    let start = *offset;
                    let (old, token) = string(raw, offset, context);
                    let key = path.last().map(String::as_str).unwrap_or("");
                    let mut new = b.string(&old);
                    let current_entry = context.file == CONTROL
                        && path.first().is_some_and(|p| p == "history")
                        && path.get(1).and_then(|p| p.parse::<usize>().ok()) == b.last_history;
                    if matches!(
                        key,
                        "enrolled_at"
                            | "prepared_at"
                            | "cancelled_at"
                            | "proposed_at"
                            | "decided_at"
                    ) && (output || current_entry)
                    {
                        if let Some((expected, actual)) = &b.clock {
                            if &old == expected {
                                new = actual.clone();
                            }
                        }
                    }
                    if matches!(key, "created_at" | "updated_at") && output {
                        if let Some(actual) = b.task_clocks.get(key) {
                            new = actual.clone();
                        }
                    }
                    if let Some(actual) =
                        b.file_clocks.get(&(context.file.to_owned(), path.clone()))
                    {
                        new = actual.clone();
                    }
                    if matches!(key, "text" | "reason" | "operator") && new != old {
                        context.fail(start, "operator text is never metadata");
                    }
                    if new == old {
                        out.extend(token);
                    } else {
                        out.extend(quote(&new, output));
                    }
                }
                b'n' | b't' | b'f' => {
                    let literal: &[u8] = match raw[*offset] {
                        b'n' => b"null",
                        b't' => b"true",
                        _ => b"false",
                    };
                    if !raw[*offset..].starts_with(literal) {
                        context.fail(*offset, "invalid JSON literal");
                    }
                    out.extend_from_slice(literal);
                    *offset += literal.len();
                }
                b'-' | b'0'..=b'9' => {
                    let start = *offset;
                    if raw[*offset] == b'-' {
                        *offset += 1;
                    }
                    match context.byte(raw, *offset) {
                        b'0' => *offset += 1,
                        b'1'..=b'9' => {
                            while raw.get(*offset).is_some_and(u8::is_ascii_digit) {
                                *offset += 1;
                            }
                        }
                        _ => context.fail(*offset, "invalid JSON integer"),
                    }
                    if raw.get(*offset) == Some(&b'.') {
                        *offset += 1;
                        let digits = *offset;
                        while raw.get(*offset).is_some_and(u8::is_ascii_digit) {
                            *offset += 1;
                        }
                        if *offset == digits {
                            context.fail(*offset, "missing JSON fractional digits");
                        }
                    }
                    if matches!(raw.get(*offset), Some(b'e' | b'E')) {
                        *offset += 1;
                        if matches!(raw.get(*offset), Some(b'+' | b'-')) {
                            *offset += 1;
                        }
                        let digits = *offset;
                        while raw.get(*offset).is_some_and(u8::is_ascii_digit) {
                            *offset += 1;
                        }
                        if *offset == digits {
                            context.fail(*offset, "missing JSON exponent digits");
                        }
                    }
                    let number = &raw[start..*offset];
                    if number.iter().any(|byte| b".eE".contains(byte))
                        && !std::str::from_utf8(number)
                            .unwrap()
                            .parse::<f64>()
                            .is_ok_and(f64::is_finite)
                    {
                        context.fail(start, "nonfinite JSON number");
                    }
                    out.extend_from_slice(number);
                }
                _ => context.fail(*offset, "invalid JSON value"),
            }
        }
        let jsonl = file.ends_with(".jsonl");
        let json = output
            || file.ends_with(".json")
            || file.ends_with(".frame")
            || file.ends_with("/control-v1.bytes")
            || file.ends_with("/baseline.tasks.bytes");
        // These three exact corrupt source inputs are deliberately opaque in
        // source-free receipt/revocation cases. This is not a parse-error fallback.
        let poison = matches!(
            file,
            "coven.json" | "state/tasks.json" | "state/agents.json"
        ) && raw == b"poisoned source\xff";
        if poison || (!json && !jsonl) {
            return match std::str::from_utf8(raw) {
                Ok(raw) => self.string(raw).into_bytes(),
                Err(_) => raw.to_vec(),
            };
        }
        let mut out = Vec::new();
        if jsonl {
            if raw.is_empty() {
                return out;
            }
            let mut base = 0;
            for (index, line) in raw.split_inclusive(|byte| *byte == b'\n').enumerate() {
                let context = RewriteContext {
                    row,
                    file,
                    raw,
                    base,
                };
                let mut offset = 0;
                visit(
                    self,
                    line,
                    &mut offset,
                    &mut vec![index.to_string()],
                    &mut out,
                    output,
                    context,
                );
                whitespace(line, &mut offset, &mut out);
                if offset != line.len() {
                    context.fail(offset, "trailing bytes after the single JSONL record");
                }
                base += line.len();
            }
        } else {
            let context = RewriteContext {
                row,
                file,
                raw,
                base: 0,
            };
            let mut offset = 0;
            visit(
                self,
                raw,
                &mut offset,
                &mut vec![],
                &mut out,
                output,
                context,
            );
            whitespace(raw, &mut offset, &mut out);
            if offset != raw.len() {
                context.fail(offset, "trailing bytes after the single JSON document");
            }
        }
        out
    }
}

fn external_generation_slots(corpus: &Corpus, row: &Case) -> Vec<Slot> {
    let mut slots = row.external_metadata.clone();
    if row.code != 0
        || row.argv.first().map(String::as_str) != Some("task")
        || !matches!(row.argv.get(1).map(String::as_str), Some("add" | "assign"))
    {
        return slots;
    }
    // Pinned coven.mutate_tasks (b245ba00...) generates one fresh UUID, then
    // copies it into event_payload and result. The old capture omitted this
    // slot; never select it from a UUID-looking operator value or actual digest.
    assert!(!row.mutation);
    assert_eq!(row.category, "workflow");
    assert!(
        !row.before
            .iter()
            .any(|node| node.path == Path::new("state/task-authority.json"))
    );
    let bytes = |nodes: &[Node], path: &str| {
        let node = nodes
            .iter()
            .find(|node| node.path == Path::new(path))
            .unwrap();
        corpus.bytes(node.blob.as_ref().unwrap(), Path::new(ROOT))
    };
    let before = bytes(&row.before, "logs/events.jsonl");
    let after = bytes(&row.after, "logs/events.jsonl");
    assert!(before.is_empty() || before.ends_with(b"\n"));
    assert!(
        after.starts_with(&before),
        "{} original event prefix",
        row.id
    );
    let appended = &after[before.len()..];
    assert_eq!(appended.iter().filter(|byte| **byte == b'\n').count(), 1);
    let event = parse(appended);
    let result = parse(&corpus.bytes(&row.stdout, Path::new(ROOT)));
    assert_eq!(
        text(&event, "type"),
        if row.argv[1] == "add" {
            "task.created"
        } else {
            "task.assigned"
        }
    );
    assert_eq!(text(&result, "outcome"), "committed");
    assert!(field(&result, "warnings").as_array().unwrap().is_empty());
    for (name, raw) in [
        ("before_revision", bytes(&row.before, "state/tasks.json")),
        ("after_revision", bytes(&row.after, "state/tasks.json")),
    ] {
        let revision = format!("tasks-sha256:{}", sha(&raw));
        assert_eq!(text(&event, name), revision);
        assert_eq!(text(&result, name), revision);
    }
    let tasks = parse(&bytes(&row.after, "state/tasks.json"));
    let task = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|task| text(task, "id") == row.argv[3])
        .unwrap();
    assert_eq!(canonical(field(&result, "task")), canonical(task));
    if row.argv[1] == "add" {
        assert_eq!(canonical(field(&event, "task")), canonical(task));
    }
    let id = text(&event, "mutation_id");
    assert_eq!(id.len(), 36);
    assert_eq!(text(&result, "mutation_id"), id);
    for node in row.before.iter().filter(|node| node.kind == "file") {
        let input = corpus.bytes(node.blob.as_ref().unwrap(), Path::new(ROOT));
        assert!(
            !input.windows(id.len()).any(|part| part == id.as_bytes()),
            "{} generated mutation ID was already in input {}",
            row.id,
            node.path.display()
        );
    }
    assert!(!row.argv.iter().any(|arg| arg.contains(id)));
    slots.push(Slot {
        file: "logs/events.jsonl".into(),
        path: vec![
            serde_json::json!(before.iter().filter(|byte| **byte == b'\n').count()),
            serde_json::json!("mutation_id"),
        ],
        historical: id.into(),
        kind: "uuid-hyphenated".into(),
    });
    slots
}

fn rewrite_corpus_guards(corpus: &Corpus, provenance: &serde_json::Value) {
    fn literal(corpus: &Corpus, row: &Case) -> Bindings {
        let mut bindings = Bindings {
            root: ROOT.into(),
            ..Bindings::default()
        };
        for slot in row
            .metadata_slots
            .iter()
            .chain(&external_generation_slots(corpus, row))
        {
            match slot.kind.as_str() {
                "uuid" | "uuid-hyphenated" => {
                    assert!(slot.historical.starts_with('0'));
                    bindings.strings.insert(
                        slot.historical.clone(),
                        format!("f{}", &slot.historical[1..]),
                    );
                }
                "clock" if slot.file.is_empty() => {
                    bindings.clock = Some((
                        slot.historical.clone(),
                        "2001-02-03T04:05:06.123456+00:00".into(),
                    ));
                }
                "clock" => {
                    let path = slot
                        .path
                        .iter()
                        .map(|part| {
                            part.as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| part.as_u64().unwrap().to_string())
                        })
                        .collect::<Vec<_>>();
                    bindings.file_clocks.insert(
                        (slot.file.clone(), path.clone()),
                        "2001-02-03T04:05:06.123456+00:00".into(),
                    );
                    if slot.file == "state/tasks.json" {
                        bindings.task_clocks.insert(
                            path.last().unwrap().clone(),
                            "2001-02-03T04:05:06.123456+00:00".into(),
                        );
                    }
                }
                _ => panic!("unknown literal binding kind"),
            }
            if slot.file.is_empty()
                && slot.path.first().and_then(serde_json::Value::as_str) == Some("history")
            {
                bindings.last_history = Some(slot.path[1].as_u64().unwrap() as usize);
            }
        }
        bindings
    }

    let identity = Bindings {
        root: ROOT.into(),
        ..Bindings::default()
    };
    let number_vector = b"{\"id\":\"00000000000000000000000000000001\",\"prepared_at\":\"2026-11-02T01:02:03.123456+00:00\",\"numbers\":[1237940039285380274899124225,-0.0,1.0000,1E+0002,-0],\"operator\":\"\xce\xbb\"}";
    let number_expected = b"{\"id\":\"f0000000000000000000000000000001\",\"prepared_at\":\"2001-02-03T04:05:06.123456+00:00\",\"numbers\":[1237940039285380274899124225,-0.0,1.0000,1E+0002,-0],\"operator\":\"\xce\xbb\"}";
    let numeric_binding = Bindings {
        root: ROOT.into(),
        strings: BTreeMap::from([(
            "00000000000000000000000000000001".into(),
            "f0000000000000000000000000000001".into(),
        )]),
        clock: Some((
            "2026-11-02T01:02:03.123456+00:00".into(),
            "2001-02-03T04:05:06.123456+00:00".into(),
        )),
        ..Bindings::default()
    };
    assert_eq!(
        identity.rewrite(number_vector, true, "stdout", "literal"),
        number_vector
    );
    assert_eq!(
        numeric_binding.rewrite(number_vector, true, "stdout", "literal"),
        number_expected
    );
    assert_eq!(
        identity.rewrite(b"[INFO] human output\n", false, "stdout", "literal"),
        b"[INFO] human output\n"
    );
    for raw in [b"".as_slice(), b"{}\n{}\n", b"{}\r\n[]"] {
        assert_eq!(
            identity.rewrite(raw, false, "fixture.jsonl", "literal"),
            raw
        );
    }
    let mut proof = Sha256::new();
    let mut count = 0;
    let mut bytes = 0;
    let mut seen = BTreeSet::new();
    let mut walk = |bindings: &Bindings,
                    row: &str,
                    file: &str,
                    raw: &[u8],
                    output: bool,
                    key: Option<&str>| {
        let untouched = identity.rewrite(raw, output, file, row);
        if untouched != raw {
            let offset = untouched
                .iter()
                .zip(raw)
                .position(|(a, b)| a != b)
                .unwrap_or(untouched.len().min(raw.len()));
            RewriteContext {
                row,
                file,
                raw,
                base: 0,
            }
            .fail(offset, "identity transform changed literal bytes");
        }
        let bound = bindings.rewrite(raw, output, file, row);
        proof.update(row.as_bytes());
        proof.update([0]);
        proof.update(file.as_bytes());
        proof.update([0]);
        proof.update([u8::from(output)]);
        proof.update((bound.len() as u64).to_le_bytes());
        proof.update(&bound);
        count += 1;
        bytes += raw.len();
        if let Some(key) = key {
            seen.insert(key.to_owned());
        }
    };
    for row in &corpus.cases {
        let bindings = literal(corpus, row);
        for (phase, nodes) in [("before", &row.before), ("after", &row.after)] {
            for node in nodes.iter().filter(|node| node.kind == "file") {
                let key = node.blob.as_ref().unwrap();
                walk(
                    &bindings,
                    &format!("{}:{phase}", row.id),
                    node.path.to_str().unwrap(),
                    &corpus.bytes(key, Path::new(ROOT)),
                    false,
                    Some(key),
                );
            }
        }
        for (index, arg) in row.argv.iter().enumerate() {
            walk(
                &bindings,
                &format!("{}:request", row.id),
                &format!("argv/{index}"),
                arg.as_bytes(),
                false,
                None,
            );
        }
        for selected in &row.selected {
            if let Some(key) = &selected.blob {
                walk(
                    &bindings,
                    &format!("{}:input", row.id),
                    selected.path.to_str().unwrap(),
                    &corpus.bytes(key, Path::new(ROOT)),
                    false,
                    Some(key),
                );
            }
        }
        for (stream, key, output) in [
            (
                "stdout",
                &row.stdout,
                row.code == 0 && row.argv[0] != "init",
            ),
            ("stderr", &row.stderr, false),
        ] {
            walk(
                &bindings,
                &format!("{}:response", row.id),
                stream,
                &corpus.bytes(key, Path::new(ROOT)),
                output,
                Some(key),
            );
        }
    }
    let growth = &corpus.growth;
    for (phase, nodes) in [("before", &growth.before), ("after", &growth.after)] {
        for node in nodes.iter().filter(|node| node.kind == "file") {
            let key = node.blob.as_ref().unwrap();
            walk(
                &identity,
                &format!("growth:{phase}"),
                node.path.to_str().unwrap(),
                &corpus.bytes(key, Path::new(ROOT)),
                false,
                Some(key),
            );
        }
    }
    for (index, arg) in growth.argv.iter().enumerate() {
        walk(
            &identity,
            "growth:request",
            &format!("argv/{index}"),
            arg.as_bytes(),
            false,
            None,
        );
    }
    walk(
        &identity,
        "growth:input",
        "growth-intent.json",
        &corpus.bytes(&growth.intent, Path::new(ROOT)),
        false,
        Some(&growth.intent),
    );
    for (stream, key) in [("stdout", &growth.stdout), ("stderr", &growth.stderr)] {
        walk(
            &identity,
            "growth:response",
            stream,
            &corpus.bytes(key, Path::new(ROOT)),
            stream == "stdout",
            Some(key),
        );
    }
    for node in corpus
        .races
        .template
        .iter()
        .filter(|node| node.kind == "file")
    {
        let key = node.blob.as_ref().unwrap();
        walk(
            &identity,
            "races:template",
            node.path.to_str().unwrap(),
            &corpus.bytes(key, Path::new(ROOT)),
            false,
            Some(key),
        );
    }
    walk(
        &identity,
        "races:input",
        "race-graph.json",
        &corpus.bytes(&corpus.races.document, Path::new(ROOT)),
        false,
        Some(&corpus.races.document),
    );
    walk(
        &identity,
        "races:request",
        "argv/revision",
        corpus.races.revision.as_bytes(),
        false,
        None,
    );
    walk(
        &identity,
        "summary",
        "summary.json",
        &corpus.bytes(&corpus.summary_stdout, Path::new(ROOT)),
        false,
        Some(&corpus.summary_stdout),
    );
    let human = corpus
        .cases
        .iter()
        .filter(|row| row.argv[0] == "init")
        .map(|row| row.stdout.as_str())
        .collect::<BTreeSet<_>>();
    for (repeat_index, repeat) in provenance["raw_bindings"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        for (index, observation) in repeat["protocol"].as_array().unwrap().iter().enumerate() {
            for stream in ["stdout", "stderr"] {
                let key = observation[stream].as_str().unwrap();
                let output = stream == "stdout"
                    && observation["code"].as_i64() == Some(0)
                    && !human.contains(key);
                walk(
                    &identity,
                    &format!("protocol/{repeat_index}/{index}"),
                    stream,
                    &corpus.bytes(key, Path::new(ROOT)),
                    output,
                    Some(key),
                );
            }
        }
    }
    drop(walk);
    // Parser/binding calibration only, never new activity or native-output credit.
    assert_eq!(count, 7664);
    assert_eq!(bytes, 74_791_572);
    assert_eq!(
        seen.len(),
        corpus.blobs.len(),
        "every captured blob needs a declared transform contract"
    );
    assert_eq!(
        format!("{:x}", proof.finalize()),
        "77699a52638112cc69c8f2eda3297bdeef4997660bbe6c2b3c45fc475e6e81f6"
    );
}

#[derive(Debug, PartialEq, Eq)]
struct Identity {
    mode: u32,
    inode: u64,
    device: u64,
    mtime: (i64, i64),
    kind: &'static str,
    bytes: Vec<u8>,
}
fn inventory(root: &Path) -> BTreeMap<PathBuf, Identity> {
    fn visit(root: &Path, path: &Path, result: &mut BTreeMap<PathBuf, Identity>) {
        let m = fs::symlink_metadata(path).at(path);
        assert!(m.is_dir() || m.is_file());
        result.insert(
            path.strip_prefix(root).unwrap().to_owned(),
            Identity {
                mode: m.mode() & 0o7777,
                inode: m.ino(),
                device: m.dev(),
                mtime: (m.mtime(), m.mtime_nsec()),
                kind: if m.is_dir() { "directory" } else { "file" },
                bytes: if m.is_file() {
                    fs::read(path).at(path)
                } else {
                    vec![]
                },
            },
        );
        if m.is_dir() {
            for entry in fs::read_dir(path).at(path) {
                visit(root, &entry.at(path).path(), result);
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(root, root, &mut result);
    result
}

struct Running {
    child: Option<Child>,
    stdout: tempfile::NamedTempFile,
    stderr: tempfile::NamedTempFile,
}
impl Drop for Running {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
        }
    }
}
fn command(root: &Path, cwd: &Path, args: &[String]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_coven"));
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", root.join("no-programs"))
        .env("PYTHONPATH", root.join("no-python"))
        .env("LANG", "C.UTF-8")
        .env("TMPDIR", root.join("tmp"))
        .env("COVEN_MULTIPLEXER", "")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: 32 * 1024 * 1024 + 1,
                rlim_max: 32 * 1024 * 1024 + 1,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    command
}
fn spawn(root: &Path, cwd: &Path, args: &[String]) -> Running {
    let stdout = tempfile::NamedTempFile::new_in(root.join("tmp")).at(root.join("tmp"));
    let stderr = tempfile::NamedTempFile::new_in(root.join("tmp")).at(root.join("tmp"));
    let child = command(root, cwd, args)
        .stdout(Stdio::from(stdout.reopen().at(stdout.path())))
        .stderr(Stdio::from(stderr.reopen().at(stderr.path())))
        .spawn()
        .unwrap_or_else(|error| {
            panic!(
                "spawn {} in {} with {args:?}: {error}",
                env!("CARGO_BIN_EXE_coven"),
                cwd.display()
            )
        });
    Running {
        child: Some(child),
        stdout,
        stderr,
    }
}
fn wait(mut child: Running) -> Output {
    let start = Instant::now();
    while child.child.as_mut().unwrap().try_wait().unwrap().is_none() {
        assert!(
            child
                .stdout
                .as_file()
                .metadata()
                .at(child.stdout.path())
                .len()
                <= 32 * 1024 * 1024
        );
        assert!(
            child
                .stderr
                .as_file()
                .metadata()
                .at(child.stderr.path())
                .len()
                <= 65536
        );
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "native lifecycle child timed out"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let status = child.child.as_mut().unwrap().wait().unwrap();
    unsafe {
        libc::kill(-(child.child.as_ref().unwrap().id() as i32), libc::SIGKILL);
    }
    child.child.take();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    child
        .stdout
        .reopen()
        .at(child.stdout.path())
        .take(32 * 1024 * 1024 + 1)
        .read_to_end(&mut stdout)
        .at(child.stdout.path());
    child
        .stderr
        .reopen()
        .at(child.stderr.path())
        .take(65537)
        .read_to_end(&mut stderr)
        .at(child.stderr.path());
    assert!(stdout.len() <= 32 * 1024 * 1024 && stderr.len() <= 65536);
    Output {
        status,
        stdout,
        stderr,
    }
}
fn run(root: &Path, cwd: &Path, args: &[String]) -> Output {
    wait(spawn(root, cwd, args))
}

struct TestDirectory(Option<tempfile::TempDir>);
impl TestDirectory {
    fn path(&self) -> &Path {
        self.0.as_ref().unwrap().path()
    }
}
impl Drop for TestDirectory {
    fn drop(&mut self) {
        let directory = self.0.take().unwrap();
        let path = directory.path().to_owned();
        if let Err(error) = directory.close() {
            if thread::panicking() {
                eprintln!("lifecycle cleanup failed at {}: {error}", path.display());
            } else {
                panic!("lifecycle cleanup failed at {}: {error}", path.display());
            }
        }
    }
}
fn fixture_root() -> TestDirectory {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache"))
        .join("agent-test-runs");
    let base = base.canonicalize().at(&base);
    assert!(!base.starts_with("/tmp") && !base.starts_with("/dev/shm"));
    #[cfg(target_os = "linux")]
    {
        let name = CString::new(base.as_os_str().as_bytes()).unwrap();
        let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(unsafe { libc::statfs(name.as_ptr(), info.as_mut_ptr()) }, 0);
        let info = unsafe { info.assume_init() };
        assert_ne!(info.f_type, libc::TMPFS_MAGIC);
        assert_ne!(info.f_type as u32, 0x8584_58f6);
        assert!(u128::from(info.f_bavail) * info.f_bsize as u128 > 256 * 1024 * 1024);
    }
    let temp = tempfile::Builder::new()
        .prefix("integration-lifecycle-")
        .tempdir_in(&base)
        .at(&base);
    for name in ["tmp", "no-programs", "no-python"] {
        fs::create_dir(temp.path().join(name)).at(temp.path().join(name));
    }
    TestDirectory(Some(temp))
}

fn hashes(old: &Value, new: &Value, map: &mut BTreeMap<String, String>) {
    let a = canonical(old);
    let b = canonical(new);
    if a != b {
        map.insert(sha(&a), sha(&b));
    }
    match (old, new) {
        (Value::Object(a), Value::Object(b)) => {
            if a.get("kind").and_then(Value::as_str) == Some("task-graph-manifest") {
                let domain = b"coven-task-graph-manifest-v1\0";
                let old = [domain.as_slice(), canonical(old).as_slice()].concat();
                let new = [domain.as_slice(), canonical(new).as_slice()].concat();
                map.insert(sha(&old), sha(&new));
            }
            for (key, value) in a.entries() {
                hashes(value, b.get(key).unwrap(), map);
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            assert_eq!(a.len(), b.len());
            for (a, b) in a.iter().zip(b) {
                hashes(a, b, map);
            }
        }
        _ => {}
    }
}

fn init_manifest_profile(raw: &[u8], workspace: &Path) -> Vec<u8> {
    // a6 src/init.rs:308-318 selects PATH-safe "coven" without overrides.
    // a6 src/workspace_assets.rs:247-256 data-quotes labels for ' / % / \\.
    // Only historical expected command slots are inputs, never an actual file.
    let mut expected = std::str::from_utf8(raw).unwrap().to_owned();
    let manifest: toml::Value = toml::from_str(&expected).unwrap();
    let root = workspace.to_str().unwrap();
    assert_eq!(manifest["vars"]["COVEN_DIR"].as_str(), Some(root));
    let sessions = manifest["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    let windows = sessions[0]["windows"].as_array().unwrap();
    assert_eq!(
        windows
            .iter()
            .map(|window| window["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["orchestrator", "agent-worker", "agent-other"]
    );
    assert_eq!(expected.matches(HISTORICAL_INIT_PRODUCER).count(), 2);
    let mut patch = |old: &str, new: &str| {
        let literal = |text: &str| {
            String::from_utf8(replace_bytes(&quote(text, false), b"\x7f", b"\\u007f")).unwrap()
        };
        let line = format!("command = {}\n", literal(old));
        assert_eq!(
            expected.matches(&line).count(),
            1,
            "init profile command slot at {}",
            workspace.display()
        );
        expected = expected.replacen(&line, &format!("command = {}\n", literal(new)), 1);
    };
    let panes = windows[0]["panes"].as_array().unwrap();
    assert_eq!(
        panes
            .iter()
            .map(|pane| pane["title"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["dashboard", "events", "messages", "shell"]
    );
    for title in ["events", "messages"] {
        let pane = panes
            .iter()
            .find(|pane| pane["title"].as_str() == Some(title))
            .unwrap();
        assert_eq!(pane["dir"].as_str(), Some("${COVEN_DIR}"));
        assert_eq!(pane["role"].as_str(), Some("monitor"));
        let old =
            format!("while true; do clear; {HISTORICAL_INIT_PRODUCER} {title}; sleep 2; done");
        assert_eq!(pane["command"].as_str(), Some(old.as_str()));
        patch(
            &old,
            &format!("while true; do clear; coven {title}; sleep 2; done"),
        );
    }
    for (agent, window) in ["worker", "other"].iter().zip(&windows[1..]) {
        let panes = window["panes"].as_array().unwrap();
        assert_eq!(panes.len(), 1);
        assert_eq!(panes[0]["title"].as_str(), Some(*agent));
        assert_eq!(panes[0]["dir"].as_str(), Some("${COVEN_DIR}"));
        let old = panes[0]["command"].as_str().unwrap();
        let prefix = format!("printf 'Agent: {agent}\\nPrompt: {root}/prompts/{agent}.md\\n'");
        let tail = old
            .strip_prefix(&prefix)
            .expect("historical generated agent label prefix");
        assert!(tail.starts_with("; "));
        if root.contains(['\'', '%', '\\']) {
            // Both fixed label arguments contain a space, so POSIX shlex quoting
            // always uses single quotes and escapes only embedded apostrophes.
            let prompt = format!("Prompt: {root}/prompts/{agent}.md").replace('\'', "'\"'\"'");
            let label = format!("printf '%s\\n' 'Agent: {agent}' '{prompt}'");
            patch(old, &format!("{label}{tail}"));
        }
    }
    expected.into_bytes()
}

fn expected_files(
    corpus: &Corpus,
    row: &Case,
    bindings: &mut Bindings,
) -> BTreeMap<PathBuf, Vec<u8>> {
    let originals = row
        .after
        .iter()
        .filter(|n| n.kind == "file")
        .map(|n| {
            let raw = corpus.bytes(n.blob.as_ref().unwrap(), &bindings.root);
            let raw = if row.code == 0
                && row.argv.first().map(String::as_str) == Some("init")
                && n.path == Path::new("tmux/coven.toml")
            {
                assert!(
                    !row.before.iter().any(|input| input.path == n.path),
                    "profile applies only to newly generated init output"
                );
                init_manifest_profile(&raw, &bindings.root.join(&row.workspace))
            } else {
                raw
            };
            (n.path.clone(), raw)
        })
        .collect::<BTreeMap<_, _>>();
    // Dependency order: payload, envelope, frame bytes, manifest, marker, control
    // revision. Every repair is derived from independent historical bytes only.
    let mut converged = false;
    for _ in 0..12 {
        let previous = bindings.strings.clone();
        for (path, raw) in &originals {
            let new = bindings.rewrite(raw, false, path.to_str().unwrap(), &row.id);
            if raw != &new {
                bindings.strings.insert(sha(raw), sha(&new));
                if path.extension().is_none_or(|e| e != "jsonl")
                    && matches!(raw.first(), Some(b'{') | Some(b'['))
                {
                    hashes(&parse(raw), &parse(&new), &mut bindings.strings);
                }
            }
            if path == Path::new(CONTROL) {
                let old = parse(raw);
                let new = parse(&new);
                let version = match field(&old, "schema_version") {
                    Value::Number(Number::Integer(v)) => v.as_str(),
                    _ => panic!(),
                };
                let generation = match field(&old, "generation") {
                    Value::Number(Number::Integer(v)) => v.as_str(),
                    _ => panic!(),
                };
                let old_revision = format!(
                    "execution-control-v{version}:{}:{generation}:{}",
                    text(&old, "execution_authority_id"),
                    sha(&canonical(&old))
                );
                let new_revision = format!(
                    "execution-control-v{version}:{}:{generation}:{}",
                    text(&new, "execution_authority_id"),
                    sha(&canonical(&new))
                );
                bindings.strings.insert(old_revision, new_revision);
            }
        }
        if previous == bindings.strings {
            converged = true;
            break;
        }
    }
    assert!(
        converged,
        "independent expected-side digest dependency repair did not converge"
    );
    originals
        .into_iter()
        .map(|(path, raw)| {
            (
                PathBuf::from(bindings.string(path.to_str().unwrap())),
                bindings.rewrite(&raw, false, path.to_str().unwrap(), &row.id),
            )
        })
        .collect()
}

fn expected_mode(node: &Node, path: &Path, existed: bool, import_epoch: Option<&str>) -> u32 {
    // Same explicit activation disposition: Python requested 0755; native
    // requests 0700 for only these three newly imported directories. Existing
    // directories, files and raw backups retain their literal historical modes.
    if !existed
        && node.kind == "directory"
        && node.mode == 0o755
        && import_epoch.is_some_and(|epoch| {
            let base = Path::new("state/task-ledger");
            [
                base.to_path_buf(),
                base.join(epoch),
                base.join(epoch).join("frames"),
            ]
            .iter()
            .any(|candidate| candidate.as_path() == path)
        })
    {
        0o700
    } else {
        node.mode
    }
}

fn exact_tree(
    corpus: &Corpus,
    row: &Case,
    workspace: &Path,
    bindings: &mut Bindings,
    before: &BTreeMap<PathBuf, Identity>,
) {
    let expected = expected_files(corpus, row, bindings);
    let actual = inventory(workspace);
    let import_epoch = if row.code == 0
        && row.argv.first().map(String::as_str) == Some("state")
        && row.argv.get(1).map(String::as_str) == Some("import-tasks")
    {
        let slot = row
            .external_metadata
            .iter()
            .find(|slot| {
                slot.file == "state/task-authority.json"
                    && slot.path.len() == 1
                    && slot.path[0].as_str() == Some("epoch_id")
            })
            .unwrap();
        Some(bindings.string(&slot.historical))
    } else {
        None
    };
    let names = row
        .after
        .iter()
        .map(|n| {
            PathBuf::from(bindings.string(n.path.to_str().unwrap()))
                .components()
                .filter(|c| !matches!(c, Component::CurDir))
                .collect::<PathBuf>()
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        actual.keys().cloned().collect::<BTreeSet<_>>(),
        names,
        "{} complete namespace",
        row.id
    );
    for node in &row.after {
        let path = PathBuf::from(bindings.string(node.path.to_str().unwrap()));
        let path = path
            .components()
            .filter(|c| !matches!(c, Component::CurDir))
            .collect::<PathBuf>();
        let got = &actual[&path];
        assert_eq!(
            got.mode,
            expected_mode(
                node,
                &path,
                before.contains_key(&path),
                import_epoch.as_deref()
            ),
            "{} {path:?} mode",
            row.id
        );
        assert_eq!(got.kind, node.kind, "{} {path:?} type", row.id);
        if node.kind == "file" {
            let wanted = &expected[&path];
            if got.bytes != *wanted {
                let offset = got
                    .bytes
                    .iter()
                    .zip(wanted)
                    .position(|(a, b)| a != b)
                    .unwrap_or(got.bytes.len().min(wanted.len()));
                let start = offset.saturating_sub(60);
                panic!(
                    "{} {path:?} complete historical/native-profile bytes differ at {offset}; actual {} bytes SHA256 {}; expected {} bytes SHA256 {}; actual context {:?}; expected context {:?}",
                    row.id,
                    got.bytes.len(),
                    sha(&got.bytes),
                    wanted.len(),
                    sha(wanted),
                    String::from_utf8_lossy(&got.bytes[start..got.bytes.len().min(offset + 100)]),
                    String::from_utf8_lossy(&wanted[start..wanted.len().min(offset + 100)])
                );
            }
        }
    }
    if row.code != 0
        || !row.mutation
        || row
            .before
            .iter()
            .map(|n| (&n.path, &n.blob))
            .eq(row.after.iter().map(|n| (&n.path, &n.blob)))
    {
        // init/task add/import are intentionally mutating workflow operations.
        if row.code != 0 || row.category == "read" || row.mutation {
            assert_eq!(
                &actual, before,
                "{} refusal/read/replay rewrote runtime objects",
                row.id
            );
        }
    }
    if row.mutation && row.code == 0 {
        for (path, old) in before {
            if path == Path::new(CONTROL) {
                let new = &actual[path];
                if old.bytes != new.bytes {
                    assert_eq!(old.mode, new.mode);
                    assert_ne!(old.inode, new.inode, "atomic control replacement");
                }
            } else if !path.as_os_str().is_empty()
                && path != Path::new("state")
                && path != Path::new("state/execution")
            {
                assert_eq!(
                    actual.get(path),
                    Some(old),
                    "{} secondary/evidence write at {path:?}",
                    row.id
                );
            }
        }
    }
}

fn check_case(corpus: &Corpus, row: &Case) {
    let temp = fixture_root();
    let root = temp.path();
    let workspace = root.join(&row.workspace);
    let mut bindings = Bindings {
        root: root.to_owned(),
        ..Bindings::default()
    };
    corpus.install(&row.before, &workspace, &bindings);
    for input in &row.selected {
        safe(&input.path);
        if let Some(blob) = &input.blob {
            fs::write(root.join(&input.path), corpus.bytes(blob, root)).at(root.join(&input.path));
        }
    }
    let before = inventory(&workspace);
    let args = row
        .argv
        .iter()
        .map(|a| bindings.string(a))
        .collect::<Vec<_>>();
    let actual = run(root, &workspace, &args);
    assert_eq!(
        actual.status.code(),
        Some(row.code),
        "{} {:?}: {}",
        row.id,
        args,
        String::from_utf8_lossy(&actual.stderr)
    );
    if row.code != 0 {
        assert!(
            actual.stdout.is_empty() && !actual.stderr.is_empty() && actual.stderr.len() <= 65536
        );
        assert_eq!(
            inventory(&workspace),
            before,
            "{} refusal changed bytes/mode/inode/namespace",
            row.id
        );
        assert!(corpus.bytes(&row.stdout, root).is_empty());
        assert!(!corpus.bytes(&row.stderr, root).is_empty());
        return;
    }
    assert!(actual.stderr.is_empty(), "{} {:?}", row.id, actual.stderr);
    if !row.metadata_slots.is_empty() {
        let control = parse(&fs::read(workspace.join(CONTROL)).at(workspace.join(CONTROL)));
        bindings.last_history = Some(field(&control, "history").as_array().unwrap().len() - 1);
        for slot in &row.metadata_slots {
            bindings.slot(slot, &control);
        }
    }
    for slot in &external_generation_slots(corpus, row) {
        let bytes = fs::read(workspace.join(&slot.file)).at(workspace.join(&slot.file));
        let value = if slot.file.ends_with(".jsonl") {
            Value::Array(
                bytes
                    .split(|b| *b == b'\n')
                    .filter(|line| !line.is_empty())
                    .map(parse)
                    .collect(),
            )
        } else {
            parse(&bytes)
        };
        bindings.slot(slot, &value);
    }
    exact_tree(corpus, row, &workspace, &mut bindings, &before);
    // init's public protocol is human [INFO] lines, not a JSON array merely
    // because its first byte is '['. Every other successful captured route is JSON.
    let json_output = row.argv.first().map(String::as_str) != Some("init");
    let expected = bindings.rewrite(
        &corpus.bytes(&row.stdout, root),
        json_output,
        "stdout",
        &row.id,
    );
    if row.diagnostic.is_some() {
        // The original permits only this bounded exception-prose difference.
        check_source_diagnostic(&actual.stdout, &expected);
        presentation(&actual.stdout, args.iter().any(|a| a == "--json"));
    } else if actual.stdout.first() == Some(&b'{') {
        assert_eq!(
            canonical(&parse(&actual.stdout)),
            canonical(&parse(&expected)),
            "{} full typed result",
            row.id
        );
        presentation(&actual.stdout, args.iter().any(|a| a == "--json"));
    } else {
        assert_eq!(actual.stdout, expected, "{} complete stdout", row.id);
    }
    // Replay the complete authority through the public native CLI, not a parser
    // of a receipt projection. This extra guard is not an inventory activity.
    if row.mutation && workspace.join(CONTROL).exists() {
        let before = inventory(&workspace);
        let output = run(
            root,
            &workspace,
            &[
                "execution".into(),
                "history".into(),
                workspace.to_str().unwrap().into(),
                "--json".into(),
            ],
        );
        assert!(
            output.status.success(),
            "complete authority replay: {:?}",
            output.stderr
        );
        assert_eq!(inventory(&workspace), before);
    }
}

fn presentation(raw: &[u8], compact: bool) {
    assert!(raw.is_ascii() && raw.ends_with(b"\n") && !raw.ends_with(b"\n\n"));
    if compact {
        assert!(!raw[..raw.len() - 1].contains(&b'\n'));
    } else {
        let mut expected = pretty(&parse(raw), 0);
        expected.push(b'\n');
        assert_eq!(raw, expected);
    }
}

fn pretty(v: &Value, depth: usize) -> Vec<u8> {
    let (open, close, entries): (u8, u8, Vec<(Option<&str>, &Value)>) = match v {
        Value::Object(object) => (
            b'{',
            b'}',
            object
                .entries()
                .iter()
                .map(|(k, v)| (Some(k.as_str()), v))
                .collect(),
        ),
        Value::Array(array) => (b'[', b']', array.iter().map(|v| (None, v)).collect()),
        Value::String(value) => return quote(value, true),
        _ => return canonical(v),
    };
    let mut out = vec![open];
    if !entries.is_empty() {
        out.push(b'\n');
        for (i, (key, value)) in entries.iter().enumerate() {
            out.extend(vec![b' '; (depth + 1) * 2]);
            if let Some(key) = key {
                out.extend(quote(key, true));
                out.extend_from_slice(b": ");
            }
            out.extend(pretty(value, depth + 1));
            if i + 1 != entries.len() {
                out.push(b',');
            }
            out.push(b'\n');
        }
        out.extend(vec![b' '; depth * 2]);
    }
    out.push(close);
    out
}

fn check_source_diagnostic(actual: &[u8], expected: &[u8]) {
    fn bind(v: &Value, expected: &Value, path: &mut Vec<String>, count: &mut usize) -> Value {
        match (v, expected) {
            (Value::Object(a), Value::Object(b)) => {
                assert_eq!(a.entries().len(), b.entries().len());
                Value::object(
                    b.entries()
                        .iter()
                        .map(|(key, wanted)| {
                            path.push(key.clone());
                            let got = a.get(key).unwrap();
                            let permitted = key == "error"
                                && matches!(
                                    path.first().map(String::as_str),
                                    Some("source_assessment") | Some("execution")
                                )
                                || key == "reason"
                                    && path.iter().any(|p| p == "source_binding")
                                    && b.get("status").and_then(Value::as_str)
                                        == Some("source_unavailable");
                            let value = if permitted {
                                let text = got.as_str().unwrap();
                                assert!(
                                    text.len() <= 4096
                                        && text
                                            .starts_with("Current source could not be assessed: ")
                                );
                                let suffix = text
                                    .strip_prefix("Current source could not be assessed: ")
                                    .unwrap();
                                assert!(
                                    [
                                        "invalid_compat_json",
                                        "invalid_workspace_toml",
                                        "unsupported_multiplexer",
                                        "invalid_workspace_record_list",
                                        "invalid_lead_record",
                                        "invalid_utf8",
                                        "invalid_execution_source_revision",
                                        "unsupported_nonfinite_json",
                                        "unsupported_or_invalid_json_scalar",
                                        "pending_task_import",
                                        "invalid_action_fields"
                                    ]
                                    .contains(&suffix)
                                );
                                assert!(
                                    wanted
                                        .as_str()
                                        .unwrap()
                                        .starts_with("Current source could not be assessed:")
                                );
                                *count += 1;
                                wanted.clone()
                            } else {
                                bind(got, wanted, path, count)
                            };
                            path.pop();
                            (key.clone(), value)
                        })
                        .collect(),
                )
                .unwrap()
            }
            (Value::Array(a), Value::Array(b)) => {
                assert_eq!(a.len(), b.len());
                Value::Array(
                    a.iter()
                        .zip(b)
                        .map(|(a, b)| bind(a, b, path, count))
                        .collect(),
                )
            }
            _ => v.clone(),
        }
    }
    let actual = parse(actual);
    let expected = parse(expected);
    let mut count = 0;
    let bound = bind(&actual, &expected, &mut vec![], &mut count);
    assert!(count > 0);
    assert_eq!(canonical(&bound), canonical(&expected));
}

pub fn run_parent() {
    let corpus = Corpus::load();
    historical_encoding_guards(&corpus);
    import_mode_guards();
    init_manifest_profile_guards(&corpus);
    let mut activities = BTreeMap::new();
    for row in &corpus.cases {
        check_case(&corpus, row);
        credit(&mut activities, &row.category);
    }
    growth(&corpus);
    // Keep the original category labels for exact accounting, not as claims of
    // live Python. This activity is now historical acceptance + native refusal.
    credit(&mut activities, "oracle-growth-characterization");
    fresh_flows(&corpus, &mut activities);
    races(&corpus, &mut activities);
    assert_eq!(
        serde_json::to_value(&activities).unwrap(),
        corpus.summary["categories"]
    );
    assert_eq!(activities.values().sum::<usize>(), 140);
    assert!(
        !corpus
            .bytes(
                &corpus.summary_stdout,
                Path::new("/historical-root-binding")
            )
            .is_empty()
    );
    println!(
        "{}",
        serde_json::json!({
            "parent": "temporary_python_execution_lifecycle_cli_parity",
            "original_cli_contracts_passed": corpus.cases.len(),
            "original_activities_passed": activities.values().sum::<usize>(),
            "fresh_native_flows_passed": 4,
            "native_cli_races_passed": activities["oracle-process-races"],
            "native_sdk_libc_lock_probes_passed": corpus.races.scenarios.len() * 5,
            "categories": activities,
            "historical_python_interoperability": "historical-only",
            "native_executed": true
        })
    );
}

fn historical_encoding_guards(corpus: &Corpus) {
    // Literal Python ensure_ascii=False preimage and hashes, not native encoder
    // output. Keep ASCII presentation distinct, including Unicode object keys.
    let value = parse(br#"{"\u03bb":true,"text":"\u03bb","negative_zero":-0.0,"float":1.0,"big":1237940039285380274899124225}"#);
    let preimage = b"{\"big\":1237940039285380274899124225,\"float\":1.0,\"negative_zero\":-0.0,\"text\":\"\xce\xbb\",\"\xce\xbb\":true}";
    assert_eq!(canonical(&value), preimage);
    assert_eq!(
        sha(preimage),
        "99c998a4e9e037fc94058e349e1c25753f3d715796b52041bb62149ed1a20560"
    );
    assert_eq!(
        sha(&[
            b"coven-task-graph-manifest-v1\0".as_slice(),
            preimage.as_slice()
        ]
        .concat()),
        "8400829f1f70f0f418c7300a1de01389de18fd418dd7a8f33bf9373ae818b227"
    );
    assert_eq!(quote("\u{03bb}", false), b"\"\xce\xbb\"");
    assert_eq!(quote("\u{03bb}", true), br#""\u03bb""#);
    assert_eq!(quote("\u{7f}", false), b"\"\x7f\"");
    assert_eq!(quote("\u{7f}", true), br#""\u007f""#);
    assert_eq!(pretty(&Value::String("\u{03bb}".into()), 0), br#""\u03bb""#);
    assert!(pretty(&value, 0).is_ascii());

    let row = &corpus.cases[7];
    assert_eq!(row.id, "008");
    let node = row
        .after
        .iter()
        .find(|node| node.path == Path::new(CONTROL))
        .unwrap();
    let raw = corpus.bytes(node.blob.as_ref().unwrap(), Path::new("/unused-root"));
    let control = parse(&raw);
    assert_eq!(canonical(&control), raw.strip_suffix(b"\n").unwrap());
    assert_eq!(
        revision(&control),
        "execution-control-v1:00000000000000000000000000000004:3:7c4b7090428b887634c942599b765d973976a36b64dd4e666fe68d57253e123a"
    );

    let row = &corpus.cases[47];
    assert_eq!(row.id, "048");
    let output = parse(&corpus.bytes(&row.stdout, Path::new("/unused-root")));
    let result = field(&output, "result");
    let preimage = canonical(field(result, "manifest"));
    assert_eq!(preimage.len(), 1682);
    assert_eq!(
        sha(&[
            b"coven-task-graph-manifest-v1\0".as_slice(),
            preimage.as_slice()
        ]
        .concat()),
        "58c74b38b1f4671e687f5ab611f8ccc3ad10f229524f9320094a0df42e217e07"
    );
    assert_eq!(
        text(result, "graph_digest"),
        "task-graph-manifest-v1:58c74b38b1f4671e687f5ab611f8ccc3ad10f229524f9320094a0df42e217e07"
    );
}

fn import_mode_guards() {
    let epoch = "0123456789abcdef0123456789abcdef";
    let node = Node {
        path: PathBuf::new(),
        mode: 0o755,
        kind: "directory".into(),
        blob: None,
    };
    let base = Path::new("state/task-ledger");
    for path in [
        base.to_path_buf(),
        base.join(epoch),
        base.join(epoch).join("frames"),
    ] {
        assert_eq!(expected_mode(&node, &path, false, Some(epoch)), 0o700);
        assert_eq!(expected_mode(&node, &path, true, Some(epoch)), 0o755);
        assert_eq!(expected_mode(&node, &path, false, None), 0o755);
        let file = Node {
            kind: "file".into(),
            ..node.clone()
        };
        assert_eq!(expected_mode(&file, &path, false, Some(epoch)), 0o755);
        let private = Node {
            mode: 0o750,
            ..node.clone()
        };
        assert_eq!(expected_mode(&private, &path, false, Some(epoch)), 0o750);
    }
    for path in [
        base.join("other"),
        base.join(epoch).join("other"),
        base.join(epoch).join("frames/other"),
        PathBuf::from("state/execution/upgrades"),
    ] {
        assert_eq!(expected_mode(&node, &path, false, Some(epoch)), 0o755);
    }
    let backup = Node {
        kind: "file".into(),
        mode: 0o640,
        ..node
    };
    assert_eq!(
        expected_mode(
            &backup,
            &base.join(epoch).join("baseline.tasks.bytes"),
            false,
            Some(epoch)
        ),
        0o640
    );
}

fn credit(activities: &mut BTreeMap<String, usize>, category: &str) {
    *activities.entry(category.into()).or_default() += 1;
}

fn init_manifest_profile_guards(corpus: &Corpus) {
    let rows = corpus
        .cases
        .iter()
        .filter(|row| row.argv.first().map(String::as_str) == Some("init"))
        .collect::<Vec<_>>();
    assert_eq!(
        rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        ["001", "036", "098", "119"]
    );
    let mut proof = Vec::new();
    for row in rows {
        let node = row
            .after
            .iter()
            .find(|node| node.path == Path::new("tmux/coven.toml"))
            .unwrap();
        let captured = corpus.bytes(node.blob.as_ref().unwrap(), Path::new(ROOT));
        for root in [
            "/expected-profile-root",
            "/expected-profile%root",
            "/expected-profile'root",
            "/expected-profile\\root",
        ] {
            // Bind synthetic roots as TOML string data, including backslashes.
            let escaped = quote(root, false);
            let historical =
                replace_bytes(&captured, ROOT.as_bytes(), &escaped[1..escaped.len() - 1]);
            let expected =
                init_manifest_profile(&historical, &Path::new(root).join(&row.workspace));
            proof.extend_from_slice(row.id.as_bytes());
            proof.push(0);
            proof.extend_from_slice(root.as_bytes());
            proof.push(0);
            proof.extend_from_slice(&expected);
            proof.push(0);
        }
    }
    // Literal complete 4-target x 4-root matrix, independently verified with
    // Python tomllib/json/shlex and the historical manifests, never native files.
    assert_eq!(
        sha(&proof),
        "c93a7aa34ecf178abf52fd5515924eca0ffbd0704e71118bd4181bdea07c8a16"
    );
}

fn growth(corpus: &Corpus) {
    let temp = fixture_root();
    let root = temp.path();
    let row = &corpus.growth;
    assert_eq!(row.code, 0);
    assert!(corpus.bytes(&row.stderr, root).is_empty());
    assert_eq!(
        text(
            field(&parse(&corpus.bytes(&row.stdout, root)), "result"),
            "state"
        ),
        "prepared"
    );
    assert_ne!(
        row.before
            .iter()
            .find(|n| n.path == Path::new(CONTROL))
            .unwrap()
            .blob,
        row.after
            .iter()
            .find(|n| n.path == Path::new(CONTROL))
            .unwrap()
            .blob
    );
    let workspace = root.join(&row.workspace);
    let bindings = Bindings {
        root: root.to_owned(),
        ..Bindings::default()
    };
    corpus.install(&row.before, &workspace, &bindings);
    // Same original intent, not a smaller native-only smoke input.
    fs::write(
        root.join("growth-intent.json"),
        corpus.bytes(&row.intent, root),
    )
    .at(root.join("growth-intent.json"));
    let before = inventory(&workspace);
    let args = row
        .argv
        .iter()
        .map(|a| bindings.string(a))
        .collect::<Vec<_>>();
    let output = run(root, &workspace, &args);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unsupported_execution_escape_capacity")
    );
    assert_eq!(
        inventory(&workspace),
        before,
        "native-only headroom refusal changed runtime objects"
    );
    let inspect = run(
        root,
        &workspace,
        &[
            "execution".into(),
            "inspect".into(),
            workspace.to_str().unwrap().into(),
            "--json".into(),
        ],
    );
    assert!(inspect.status.success());
    assert_eq!(inventory(&workspace), before);
}

// Fresh workflows and contention are below; they never use frozen outcomes.
struct Live<'a> {
    root: &'a Path,
    workspace: PathBuf,
}
impl<'a> Live<'a> {
    fn new(root: &'a Path, name: &str, tasks: &[&str]) -> Self {
        let live = Self {
            root,
            workspace: root.join(name),
        };
        fs::create_dir(&live.workspace).at(&live.workspace);
        live.call(
            &[
                "init",
                live.path(),
                "--blank",
                "--agents",
                "worker,other",
                "--multiplexer",
                "tmux",
            ],
            0,
        );
        for task in tasks {
            live.call(
                &[
                    "task",
                    "add",
                    live.path(),
                    task,
                    "--owner",
                    "worker",
                    "--json",
                ],
                0,
            );
        }
        let values = parse(
            &fs::read(live.workspace.join("state/tasks.json"))
                .at(live.workspace.join("state/tasks.json")),
        );
        assert_eq!(
            values
                .as_array()
                .unwrap()
                .iter()
                .map(|v| text(v, "id"))
                .collect::<Vec<_>>(),
            tasks
        );
        live
    }
    fn path(&self) -> &str {
        self.workspace.to_str().unwrap()
    }
    fn call(&self, args: &[&str], code: i32) -> Option<Value> {
        self.owned(
            &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
            code,
        )
    }
    fn owned(&self, args: &[String], code: i32) -> Option<Value> {
        let before = inventory(&self.workspace);
        let output = run(self.root, &self.workspace, args);
        assert_eq!(
            output.status.code(),
            Some(code),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        if code != 0 {
            assert!(output.stdout.is_empty() && !output.stderr.is_empty());
            assert_eq!(inventory(&self.workspace), before);
            return None;
        }
        assert!(output.stderr.is_empty());
        if output.stdout.first() != Some(&b'{') {
            return None;
        }
        let value = parse(&output.stdout);
        if value.as_object().unwrap().get("authorization").is_some() {
            assert_eq!(text(&value, "authorization"), "none");
            assert!(matches!(field(&value, "dispatchable"), Value::Bool(false)));
        }
        Some(value)
    }
    fn pin(&self) -> String {
        if !self.workspace.join(CONTROL).exists() {
            return "execution-disabled:v1".into();
        }
        revision(&parse(
            &fs::read(self.workspace.join(CONTROL)).at(self.workspace.join(CONTROL)),
        ))
    }
    fn tasks(&self) -> String {
        text(
            &self
                .call(&["task", "list", self.path(), "--json"], 0)
                .unwrap(),
            "revision",
        )
        .to_owned()
    }
    fn args(
        &self,
        route: &str,
        key: &str,
        selectors: &[&str],
        flags: &[&str],
        tasks: bool,
    ) -> Vec<String> {
        let mut args = route
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        args.push(self.path().into());
        args.extend(selectors.iter().map(|s| s.to_string()));
        args.extend(flags.iter().map(|s| s.to_string()));
        args.extend([
            "--expect-execution-revision".into(),
            self.pin(),
            "--request-id".into(),
            key.into(),
        ]);
        if tasks {
            args.extend(["--expect-tasks-revision".into(), self.tasks()]);
        }
        args.push("--json".into());
        args
    }
    fn write(
        &self,
        route: &str,
        key: &str,
        selectors: &[&str],
        flags: &[&str],
        tasks: bool,
        code: i32,
    ) -> (Vec<String>, Option<Value>) {
        let args = self.args(route, key, selectors, flags, tasks);
        let value = self.owned(&args, code);
        (args, value)
    }
    fn ready(&self, tasks: &[&str]) -> Vec<String> {
        let (enabled, _) = self.write("execution enable", "enable", &[], &[], false, 0);
        for task in tasks {
            let (args, enrolled) = self.write(
                "execution enroll",
                &format!("enroll-{task}"),
                &[task],
                &[],
                true,
                0,
            );
            let enrolled = enrolled.unwrap();
            let before = inventory(&self.workspace);
            let replay = self.owned(&args, 0).unwrap();
            assert_eq!(
                canonical(field(&enrolled, "result")),
                canonical(field(&replay, "result"))
            );
            assert!(matches!(
                field(field(&replay, "delivery"), "replayed"),
                Value::Bool(true)
            ));
            assert_eq!(inventory(&self.workspace), before);
        }
        enabled
    }
    fn cancel(&self, id: &str, key: &str) {
        self.write(
            "task attempt cancel",
            key,
            &[id],
            &["--reason", " exact operator cancellation "],
            false,
            0,
        );
    }
    fn selected(&self, args: &[String], flag: &str, equal: &Path) {
        let index = args.iter().position(|a| a == flag).unwrap() + 1;
        let path = Path::new(&args[index]);
        let raw = fs::read(path).at(path);
        fs::write(equal, &raw).at(equal);
        let mut alternate = args.to_vec();
        alternate[index] = equal.to_str().unwrap().into();
        let replay = self.owned(&alternate, 0).unwrap();
        assert!(matches!(
            field(field(&replay, "delivery"), "replayed"),
            Value::Bool(true)
        ));
        fs::remove_file(path).at(path);
        self.owned(args, 1); // Selected input admission must precede receipt lookup.
        fs::write(path, raw).at(path);
    }
}

fn replace(v: &Value, key: &str, value: Value) -> Value {
    let mut entries = v.as_object().unwrap().entries().to_vec();
    if let Some((_, old)) = entries.iter_mut().find(|(k, _)| k == key) {
        *old = value;
    } else {
        entries.push((key.into(), value));
    }
    Value::object(entries).unwrap()
}
fn revision(control: &Value) -> String {
    format!(
        "execution-control-v{}:{}:{}:{}",
        String::from_utf8(canonical(field(control, "schema_version"))).unwrap(),
        text(control, "execution_authority_id"),
        String::from_utf8(canonical(field(control, "generation"))).unwrap(),
        sha(&canonical(control))
    )
}
fn resign(control: &Value) -> Value {
    let mut history = field(control, "history").as_array().unwrap().to_vec();
    for index in 1..history.len() {
        let prefix = replace(
            &replace(
                control,
                "generation",
                Value::integer(&index.to_string()).unwrap(),
            ),
            "history",
            Value::Array(history[..index].to_vec()),
        );
        let binding = replace(
            field(&history[index], "binding"),
            "expected_execution_revision",
            Value::String(revision(&prefix)),
        );
        history[index] = replace(&history[index], "binding", binding);
    }
    replace(control, "history", Value::Array(history))
}

fn fresh_flows(corpus: &Corpus, activities: &mut BTreeMap<String, usize>) {
    let temp = fixture_root();
    let root = temp.path();
    let intent_blob = corpus
        .cases
        .iter()
        .flat_map(|r| &r.selected)
        .find_map(|s| s.blob.as_ref())
        .unwrap();
    let intent = root.join("fresh-intent.json");
    fs::write(&intent, corpus.bytes(intent_blob, root)).at(&intent);
    let path = intent.to_str().unwrap();
    let live = Live::new(root, "fresh-intent", &["zeta"]);
    let enabled = live.ready(&["zeta"]);
    let (prepared_args, prepared) = live.write(
        "task attempt prepare",
        "prepare",
        &["zeta"],
        &["--intent", path],
        true,
        0,
    );
    let prepared = prepared.unwrap();
    let aid = text(field(&prepared, "result"), "attempt_id").to_owned();
    live.selected(
        &prepared_args,
        "--intent",
        &root.join("fresh-equal-intent.json"),
    );
    credit(activities, "oracle_read_before_mutator");
    let mut conflict = prepared_args.clone();
    let pin = conflict
        .iter()
        .position(|a| a == "--expect-execution-revision")
        .unwrap()
        + 1;
    conflict[pin] = live.pin();
    live.owned(&conflict, 1);
    live.write("execution upgrade", "blocked-upgrade", &[], &[], false, 1);
    live.call(
        &["task", "assign", live.path(), "zeta", "other", "--json"],
        1,
    );
    live.call(
        &[
            "state",
            "import-tasks",
            live.path(),
            "--expect-revision",
            &live.tasks(),
            "--json",
        ],
        1,
    );
    live.cancel(&aid, "cancel");
    let control = live.workspace.join(CONTROL);
    let mut raw = fs::read(&control).at(&control);
    raw.extend_from_slice(b"\n\n");
    fs::write(&control, &raw).at(&control);
    fs::set_permissions(&control, fs::Permissions::from_mode(0o640)).at(&control);
    let (upgrade_args, upgraded) = live.write("execution upgrade", "upgrade", &[], &[], false, 0);
    let upgraded = upgraded.unwrap();
    let backup = live
        .workspace
        .join(text(field(&upgraded, "result"), "backup_path"));
    assert_eq!(fs::read(&backup).at(&backup), raw);
    assert_eq!(fs::metadata(&backup).at(&backup).mode() & 0o777, 0o640);
    fs::remove_file(&backup).at(&backup);
    live.owned(&upgrade_args, 0);
    let replay = live.owned(&enabled, 0).unwrap();
    assert!(matches!(
        field(field(&replay, "delivery"), "replayed"),
        Value::Bool(true)
    ));
    let replay = live.owned(&prepared_args, 0).unwrap();
    assert_eq!(
        canonical(field(&prepared, "result")),
        canonical(field(&replay, "result"))
    );
    assert_eq!(
        text(field(&replay, "delivery"), "attempt_state"),
        "cancelled_before_submission"
    );
    let (_, unmanaged) = live.write(
        "task attempt prepare",
        "unmanaged",
        &["zeta"],
        &["--intent", path],
        true,
        0,
    );
    let unmanaged = unmanaged.unwrap();
    let record = field(field(&unmanaged, "result"), "attempt");
    assert!(matches!(field(record, "graph_binding"), Value::Null));
    assert_eq!(canonical(field(record, "schema_version")), b"2");
    live.cancel(
        text(field(&unmanaged, "result"), "attempt_id"),
        "cancel-unmanaged",
    );
    live.call(
        &[
            "state",
            "import-tasks",
            live.path(),
            "--expect-revision",
            &live.tasks(),
            "--json",
        ],
        0,
    );
    live.write(
        "task attempt prepare",
        "post-import",
        &["zeta"],
        &["--intent", path],
        true,
        1,
    );
    live.write(
        "execution enroll",
        "rebind",
        &["zeta"],
        &["--rebind-source"],
        true,
        0,
    );
    let (_, rebound) = live.write(
        "task attempt prepare",
        "post-import",
        &["zeta"],
        &["--intent", path],
        true,
        0,
    );
    let rebound = rebound.unwrap();
    assert_eq!(
        text(
            field(
                field(field(&rebound, "result"), "attempt"),
                "task_authority_identity"
            ),
            "kind"
        ),
        "task-ledger-v1"
    );
    live.cancel(
        text(field(&rebound, "result"), "attempt_id"),
        "cancel-rebound",
    );
    credit(activities, "fresh-intent");

    let live = Live::new(root, "fresh-graph", &["zeta", "alpha"]);
    let enabled = live.ready(&["zeta", "alpha"]);
    live.write("execution upgrade", "upgrade", &[], &[], false, 0);
    let document = root.join("fresh-graph.json");
    fs::write(&document, corpus.bytes(&corpus.races.document, root)).at(&document);
    let document_path = document.to_str().unwrap();
    let (proposal_args, proposal) = live.write(
        "task graph propose",
        "proposal",
        &[],
        &["--document", document_path],
        true,
        0,
    );
    let proposal = proposal.unwrap();
    let result = field(&proposal, "result");
    let rid = text(result, "graph_revision");
    let digest = text(result, "graph_digest");
    live.selected(
        &proposal_args,
        "--document",
        &root.join("fresh-equal-document.json"),
    );
    credit(activities, "oracle_read_before_mutator");
    live.write(
        "task attempt prepare",
        "unreviewed",
        &["zeta"],
        &["--graph-revision", rid],
        true,
        1,
    );
    let (review_args, review) = live.write(
        "task graph decide",
        "approve",
        &[rid],
        &[
            "--decision",
            "approve",
            "--reason",
            "  exact \\ \" \n \u{03bb} review  ",
            "--expect-graph-digest",
            digest,
        ],
        true,
        0,
    );
    let review = review.unwrap();
    let (prep_args, prepared) = live.write(
        "task attempt prepare",
        "downstream",
        &["zeta"],
        &["--graph-revision", rid],
        true,
        0,
    );
    let prepared = prepared.unwrap();
    let aid = text(field(&prepared, "result"), "attempt_id");
    let graph = live
        .call(&["task", "graph", "inspect", live.path(), rid, "--json"], 0)
        .unwrap();
    let graph = field(&graph, "graph");
    assert_eq!(
        canonical(field(graph, "dependency_order")),
        br#"["alpha","zeta"]"#
    );
    assert_eq!(
        field(graph, "affected_preparations").as_array().unwrap()[0]
            .as_str()
            .unwrap(),
        aid
    );
    live.write(
        "task graph propose",
        "reserved-successor",
        &[],
        &["--document", document_path],
        true,
        1,
    );
    let sources = ["coven.json", "state/tasks.json", "state/agents.json"].map(|p| {
        (
            p,
            fs::read(live.workspace.join(p)).at(live.workspace.join(p)),
        )
    });
    for (p, _) in &sources {
        fs::write(live.workspace.join(p), b"poisoned source\xff").at(live.workspace.join(p));
    }
    for (args, frozen) in [
        (&proposal_args, &proposal),
        (&review_args, &review),
        (&prep_args, &prepared),
    ] {
        let replay = live.owned(args, 0).unwrap();
        assert_eq!(
            canonical(field(&replay, "result")),
            canonical(field(frozen, "result"))
        );
    }
    live.owned(&enabled, 0);
    let (revoke_args, revoked) = live.write(
        "task graph decide",
        "revoke",
        &[rid],
        &[
            "--decision",
            "changes-requested",
            "--reason",
            "poisoned source is allowed",
            "--expect-graph-digest",
            digest,
        ],
        false,
        0,
    );
    let replay = live.owned(&revoke_args, 0).unwrap();
    assert_eq!(
        canonical(field(&replay, "result")),
        canonical(field(&revoked.unwrap(), "result"))
    );
    let inspected = live
        .call(
            &["task", "attempt", "inspect", live.path(), aid, "--json"],
            0,
        )
        .unwrap();
    assert_eq!(text(field(&inspected, "attempt"), "state"), "prepared");
    assert_eq!(
        text(field(&inspected, "attempt"), "graph_binding_status"),
        "planning_review_changed"
    );
    assert_eq!(
        canonical(field(field(&inspected, "attempt"), "prepared")),
        canonical(field(field(&prepared, "result"), "attempt"))
    );
    for (p, raw) in &sources {
        fs::write(live.workspace.join(p), raw).at(live.workspace.join(p));
    }
    live.call(
        &["task", "assign", live.path(), "zeta", "other", "--json"],
        1,
    );
    for (p, _) in &sources {
        fs::write(live.workspace.join(p), b"poisoned source\xff").at(live.workspace.join(p));
    }
    live.cancel(aid, "cancel-graph");
    for (p, raw) in &sources {
        fs::write(live.workspace.join(p), raw).at(live.workspace.join(p));
    }
    live.call(
        &[
            "state",
            "import-tasks",
            live.path(),
            "--expect-revision",
            &live.tasks(),
            "--json",
        ],
        0,
    );
    for task in ["zeta", "alpha"] {
        live.write(
            "execution enroll",
            &format!("rebind-{task}"),
            &[task],
            &["--rebind-source"],
            true,
            0,
        );
    }
    let (_, successor) = live.write(
        "task graph propose",
        "successor",
        &[],
        &["--document", document_path],
        true,
        0,
    );
    let successor = successor.unwrap();
    let new = field(&successor, "result");
    let next = text(new, "graph_revision");
    assert_eq!(text(field(new, "manifest"), "predecessor"), rid);
    live.write(
        "task attempt prepare",
        "next",
        &["zeta"],
        &["--graph-revision", next],
        true,
        1,
    );
    live.write(
        "task attempt prepare",
        "old",
        &["zeta"],
        &["--graph-revision", rid],
        true,
        1,
    );
    live.write(
        "task graph decide",
        "fresh-review",
        &[next],
        &[
            "--decision",
            "approve",
            "--reason",
            "fresh review",
            "--expect-graph-digest",
            text(new, "graph_digest"),
        ],
        true,
        0,
    );
    let (_, next) = live.write(
        "task attempt prepare",
        "next",
        &["zeta"],
        &["--graph-revision", next],
        true,
        0,
    );
    let next = next.unwrap();
    assert_ne!(
        text(
            field(field(field(&next, "result"), "attempt"), "graph_binding"),
            "decision_id"
        ),
        text(field(field(&review, "result"), "decision"), "decision_id")
    );
    live.cancel(
        text(field(&next, "result"), "attempt_id"),
        "cancel-successor",
    );
    credit(activities, "fresh-graph");

    let live = Live::new(root, "fresh-refusals", &["zeta"]);
    let lock = live.workspace.join("state/.workspace.lock");
    if lock.exists() {
        fs::remove_file(&lock).at(&lock);
    }
    let source = live.workspace.join("state/tasks.json");
    let original = fs::read(&source).at(&source);
    fs::write(&source, b"{}").at(&source);
    live.write("execution enable", "bad-source", &[], &[], false, 1);
    assert!(!lock.exists());
    fs::write(&source, original).at(&source);
    live.ready(&["zeta"]);
    let mut stale = live.args(
        "task attempt prepare",
        "stale",
        &["zeta"],
        &["--intent", path],
        true,
    );
    let index = stale
        .iter()
        .position(|s| s == "--expect-tasks-revision")
        .unwrap()
        + 1;
    stale[index] = "tasks-missing:v1".into();
    live.owned(&stale, 1);
    credit(activities, "refusals");

    let live = Live::new(root, "fresh-growth", &["zeta"]);
    let enabled = live.ready(&["zeta"]);
    let control = live.workspace.join(CONTROL);
    let original = parse(&fs::read(&control).at(&control));
    let padding = Value::Array(
        (0..8)
            .map(|i| {
                Value::String(if i == 7 {
                    String::new()
                } else {
                    "x".repeat(1024 * 1024)
                })
            })
            .collect(),
    );
    let extension = replace(field(&original, "extensions"), "padding", padding);
    let padded = replace(&original, "extensions", extension);
    let overhead = canonical(&padded).len() + 1;
    let mut padding = field(field(&padded, "extensions"), "padding")
        .as_array()
        .unwrap()
        .to_vec();
    padding[7] = Value::String("x".repeat(8 * 1024 * 1024 - 32768 - overhead));
    let padded = resign(&replace(
        &padded,
        "extensions",
        replace(
            field(&padded, "extensions"),
            "padding",
            Value::Array(padding),
        ),
    ));
    let mut raw = canonical(&padded);
    raw.push(b'\n');
    assert!(raw.len() < 8 * 1024 * 1024);
    fs::write(&control, &raw).at(&control);
    let before = inventory(&live.workspace);
    let args = live.args(
        "task attempt prepare",
        "growth-prepare",
        &["zeta"],
        &["--intent", path],
        true,
    );
    let output = run(root, &live.workspace, &args);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unsupported_execution_escape_capacity")
    );
    assert_eq!(inventory(&live.workspace), before);
    live.call(&["execution", "inspect", live.path(), "--json"], 0);
    let replay = live.owned(&enabled, 0).unwrap();
    assert!(matches!(
        field(field(&replay, "delivery"), "replayed"),
        Value::Bool(true)
    ));
    assert_eq!(inventory(&live.workspace), before);
    credit(activities, "growth-headroom");
}

fn flock(file: &File, mode: i32) {
    assert_eq!(unsafe { libc::flock(file.as_raw_fd(), mode) }, 0);
}
fn opened(child: &Running, lock: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        let target = fs::metadata(lock).at(lock);
        let descriptors = PathBuf::from(format!("/proc/{}/fd", child.child.as_ref().unwrap().id()));
        fs::read_dir(&descriptors)
            .at(&descriptors)
            .flatten()
            .any(|entry| {
                fs::metadata(entry.path())
                    .is_ok_and(|m| m.ino() == target.ino() && m.dev() == target.dev())
            })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (child, lock);
        thread::sleep(Duration::from_millis(100));
        true
    }
}
fn blocked(children: &mut [&mut Running], lock: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        for child in children.iter_mut() {
            assert!(child.child.as_mut().unwrap().try_wait().unwrap().is_none());
        }
        if children.iter().all(|c| opened(c, lock)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "native contender did not open persistent shared lock"
        );
        thread::sleep(Duration::from_millis(5));
    }
    thread::sleep(Duration::from_millis(50));
    for child in children {
        assert!(child.child.as_mut().unwrap().try_wait().unwrap().is_none());
        assert_eq!(
            child
                .stdout
                .as_file()
                .metadata()
                .at(child.stdout.path())
                .len(),
            0
        );
    }
}

fn races(corpus: &Corpus, activities: &mut BTreeMap<String, usize>) {
    assert_eq!(
        corpus.races.scenarios,
        [
            "CAS",
            "same-key",
            "key-conflict",
            "assignment",
            "import",
            "proposal"
        ]
    );
    for scenario in &corpus.races.scenarios {
        let temp = fixture_root();
        let root = temp.path();
        let workspace = root.join("race");
        let bindings = Bindings {
            root: root.to_owned(),
            ..Bindings::default()
        };
        corpus.install(&corpus.races.template, &workspace, &bindings);
        let live = Live { root, workspace };
        let path = root.join("race-graph.json");
        fs::write(&path, corpus.bytes(&corpus.races.document, root)).at(&path);
        let prep = live.args(
            "task attempt prepare",
            "prepare",
            &["zeta"],
            &["--graph-revision", &corpus.races.revision],
            true,
        );
        let other = match scenario.as_str() {
            "CAS" | "same-key" | "key-conflict" => {
                let mut other = prep.clone();
                if scenario == "CAS" {
                    let i = other.iter().position(|a| a == "--request-id").unwrap() + 1;
                    other[i] = "competitor".into();
                }
                if scenario == "key-conflict" {
                    let i = other.iter().position(|a| a == "zeta").unwrap();
                    other[i] = "alpha".into();
                }
                other
            }
            "assignment" => vec![
                "task".into(),
                "assign".into(),
                live.path().into(),
                "zeta".into(),
                "other".into(),
                "--json".into(),
            ],
            "import" => vec![
                "state".into(),
                "import-tasks".into(),
                live.path().into(),
                "--expect-revision".into(),
                live.tasks(),
                "--json".into(),
            ],
            "proposal" => live.args(
                "task graph propose",
                "successor",
                &[],
                &["--document", path.to_str().unwrap()],
                true,
            ),
            _ => unreachable!(),
        };
        let lock = live.workspace.join("state/.workspace.lock");
        let inode = fs::metadata(&lock).at(&lock).ino();
        let held = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock)
            .at(&lock);
        flock(&held, libc::LOCK_EX);
        let before = inventory(&live.workspace);
        let tasks = fs::read(live.workspace.join("state/tasks.json"))
            .at(live.workspace.join("state/tasks.json"));
        let initial =
            parse(&fs::read(live.workspace.join(CONTROL)).at(live.workspace.join(CONTROL)));
        let mut first = spawn(root, &live.workspace, &prep);
        let mut second = spawn(root, &live.workspace, &other);
        blocked(&mut [&mut first, &mut second], &lock);
        assert_eq!(
            inventory(&live.workspace),
            before,
            "{scenario} published before independent libc barrier release"
        );
        flock(&held, libc::LOCK_UN);
        let outputs = [wait(first), wait(second)];
        let codes = outputs
            .iter()
            .map(|o| o.status.code().unwrap())
            .collect::<Vec<_>>();
        let mut sorted = codes.clone();
        sorted.sort();
        assert_eq!(
            sorted,
            if scenario == "same-key" {
                vec![0, 0]
            } else {
                vec![0, 1]
            },
            "{scenario} {codes:?}"
        );
        for output in &outputs {
            if output.status.success() {
                assert!(output.stderr.is_empty() && !output.stdout.is_empty());
            } else {
                assert!(output.stdout.is_empty() && !output.stderr.is_empty());
            }
        }
        let final_control =
            parse(&fs::read(live.workspace.join(CONTROL)).at(live.workspace.join(CONTROL)));
        let generation = |v: &Value| {
            String::from_utf8(canonical(field(v, "generation")))
                .unwrap()
                .parse::<u64>()
                .unwrap()
        };
        let growth = u64::from(
            codes[0] == 0
                || ["CAS", "same-key", "key-conflict", "proposal"].contains(&scenario.as_str()),
        );
        assert_eq!(generation(&final_control), generation(&initial) + growth);
        if scenario == "same-key" {
            let a = parse(&outputs[0].stdout);
            let b = parse(&outputs[1].stdout);
            assert_eq!(
                canonical(field(&a, "result")),
                canonical(field(&b, "result"))
            );
            assert_ne!(
                canonical(field(field(&a, "delivery"), "replayed")),
                canonical(field(field(&b, "delivery"), "replayed"))
            );
        }
        let history = live
            .call(&["execution", "history", live.path(), "--json"], 0)
            .unwrap();
        let attempts = field(&history, "attempts").as_object().unwrap();
        if codes[0] == 0 {
            let id = text(field(&parse(&outputs[0].stdout), "result"), "attempt_id").to_owned();
            assert_eq!(text(attempts.get(&id).unwrap(), "state"), "prepared");
            assert_eq!(
                fs::read(live.workspace.join("state/tasks.json"))
                    .at(live.workspace.join("state/tasks.json")),
                tasks
            );
        } else if !["CAS", "key-conflict"].contains(&scenario.as_str()) {
            assert!(attempts.entries().is_empty());
        }
        assert_eq!(fs::metadata(&lock).at(&lock).ino(), inode);
        independent_orders(root, &live.workspace, &lock);
        credit(activities, "oracle-process-races");
    }
}

pub fn independent_lock_probe() {
    let Ok(path) = std::env::var("COVEN_LIFECYCLE_PROBE_LOCK") else {
        return;
    };
    let ready = PathBuf::from(std::env::var_os("COVEN_LIFECYCLE_PROBE_READY").unwrap());
    let release = PathBuf::from(std::env::var_os("COVEN_LIFECYCLE_PROBE_RELEASE").unwrap());
    let mode = std::env::var("COVEN_LIFECYCLE_PROBE_MODE").unwrap();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .at(&path);
    let native_guard = if mode == "native" {
        let workspace = Path::new(&path).parent().unwrap().parent().unwrap();
        Some(
            coven::storage::WorkspaceGuard::existing(workspace, Duration::from_secs(5))
                .unwrap_or_else(|error| {
                    panic!("native lock guard at {}: {error:?}", workspace.display())
                }),
        )
    } else {
        flock(
            &lock,
            if mode == "shared" {
                libc::LOCK_SH
            } else {
                libc::LOCK_EX
            },
        );
        None
    };
    fs::write(&ready, b"acquired").at(&ready);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !release.exists() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    if native_guard.is_none() {
        flock(&lock, libc::LOCK_UN);
    }
}

fn independent_orders(root: &Path, workspace: &Path, lock: &Path) {
    let inode = fs::metadata(lock).at(lock).ino();
    let before = inventory(workspace);
    for (first_mode, second_mode, compatible) in [
        ("shared", "shared", true),
        ("shared", "native", false),
        ("exclusive", "native", false),
        ("native", "shared", false),
        ("native", "exclusive", false),
    ] {
        let ready = root.join("probe-ready");
        let release = root.join("probe-release");
        let held = OpenOptions::new()
            .read(true)
            .write(true)
            .open(lock)
            .at(lock);
        let native_guard = if first_mode == "native" {
            Some(
                coven::storage::WorkspaceGuard::existing(workspace, Duration::ZERO).unwrap_or_else(
                    |error| panic!("native lock guard at {}: {error:?}", workspace.display()),
                ),
            )
        } else {
            flock(
                &held,
                if first_mode == "shared" {
                    libc::LOCK_SH
                } else {
                    libc::LOCK_EX
                },
            );
            None
        };
        let stdout = tempfile::NamedTempFile::new_in(root.join("tmp")).at(root.join("tmp"));
        let stderr = tempfile::NamedTempFile::new_in(root.join("tmp")).at(root.join("tmp"));
        let executable =
            std::env::current_exe().expect("resolve current lifecycle test executable");
        let child = Command::new(&executable)
            .args([
                "--exact",
                "lifecycle_independent_lock_probe",
                "--ignored",
                "--nocapture",
            ])
            .env_clear()
            .env("PATH", root.join("no-programs"))
            .env("TMPDIR", root.join("tmp"))
            .env("COVEN_LIFECYCLE_PROBE_LOCK", lock)
            .env("COVEN_LIFECYCLE_PROBE_READY", &ready)
            .env("COVEN_LIFECYCLE_PROBE_RELEASE", &release)
            .env("COVEN_LIFECYCLE_PROBE_MODE", second_mode)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout.reopen().at(stdout.path())))
            .stderr(Stdio::from(stderr.reopen().at(stderr.path())))
            .process_group(0)
            .spawn()
            .unwrap_or_else(|error| {
                panic!(
                    "spawn {} for lock {}: {error}",
                    executable.display(),
                    lock.display()
                )
            });
        let mut child = Running {
            child: Some(child),
            stdout,
            stderr,
        };
        if compatible {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready.exists() {
                assert!(Instant::now() < deadline);
                assert!(child.child.as_mut().unwrap().try_wait().unwrap().is_none());
                thread::sleep(Duration::from_millis(5));
            }
        } else {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !opened(&child, lock) {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(5));
            }
            thread::sleep(Duration::from_millis(50));
            assert!(!ready.exists());
        }
        assert_eq!(inventory(workspace), before);
        if native_guard.is_some() {
            drop(native_guard);
        } else {
            flock(&held, libc::LOCK_UN);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready.exists() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        // Actual process death and reap must release its independently held lock.
        child.child.as_mut().unwrap().kill().unwrap();
        let status = child.child.take().unwrap().wait().unwrap();
        assert!(!status.success());
        flock(&held, libc::LOCK_EX | libc::LOCK_NB);
        flock(&held, libc::LOCK_UN);
        drop(
            coven::storage::WorkspaceGuard::existing(workspace, Duration::ZERO).unwrap_or_else(
                |error| panic!("native lock guard at {}: {error:?}", workspace.display()),
            ),
        );
        fs::remove_file(&ready).at(&ready);
        assert_eq!(inventory(workspace), before);
        assert_eq!(fs::metadata(lock).at(lock).ino(), inode);
    }
}
