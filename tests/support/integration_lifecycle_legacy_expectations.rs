//! Independent historical bytes. Bind only the legacy oracle's explicit metadata
//! slots; checkpoint snapshot hashes are framed here, never read from native output.
use base64::Engine;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::Path};

pub type Files = BTreeMap<String, Vec<u8>>;
pub fn sha(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}
pub fn blob(value: &Value) -> Vec<u8> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(value["base64"].as_str().unwrap())
        .unwrap();
    assert_eq!(sha(&raw), value["sha256"].as_str().unwrap());
    raw
}
pub fn files(root: &Path) -> Files {
    fn visit(root: &Path, directory: &Path, result: &mut Files) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(root, &path, result);
            } else {
                assert!(path.is_file());
                result.insert(
                    path.strip_prefix(root).unwrap().to_str().unwrap().into(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut result = Files::new();
    visit(root, root, &mut result);
    result
}
pub fn frozen(value: &Value) -> Files {
    value
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), blob(v)))
        .collect()
}
pub fn rows(raw: &[u8]) -> Vec<Value> {
    raw.split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect()
}
pub fn snapshot(checkpoint: &str, raw: &[u8]) -> String {
    let mut hash = Sha256::new();
    for part in [
        b"checkpoint-snapshot-v1".as_slice(),
        checkpoint.as_bytes(),
        raw,
    ] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    format!("checkpoint-snapshot-v1:{hash:x}", hash = hash.finalize())
}
fn uuid(value: &str, hyphenated: bool) {
    let compact = value.replace('-', "");
    assert_eq!(compact.len(), 32);
    assert!(
        compact
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    assert_eq!(&compact[12..13], "4");
    assert!(matches!(&compact[16..17], "8" | "9" | "a" | "b"));
    assert_eq!(value.len(), if hyphenated { 36 } else { 32 });
    if hyphenated {
        for index in [8, 13, 18, 23] {
            assert_eq!(value.as_bytes()[index], b'-');
        }
    }
}
fn clock(value: &str) {
    assert!(
        value.ends_with("+00:00") || value.ends_with('Z'),
        "not UTC: {value}"
    );
    assert!(
        value.len() >= 20
            && value.as_bytes()[4] == b'-'
            && value.as_bytes()[7] == b'-'
            && value.as_bytes()[10] == b'T'
    );
    for index in [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18] {
        assert!(value.as_bytes()[index].is_ascii_digit());
    }
    assert_eq!(value.as_bytes()[13], b':');
    assert_eq!(value.as_bytes()[16], b':');
    let number = |range: std::ops::Range<usize>| value[range].parse::<u32>().unwrap();
    let year = number(0..4);
    assert!(year > 0);
    let month = number(5..7);
    let day = number(8..10);
    assert!((1..=12).contains(&month));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    assert!((1..=days[(month - 1) as usize]).contains(&day));
    assert!(number(11..13) < 24 && number(14..16) < 60 && number(17..19) < 60);
    let end = value.len() - if value.ends_with('Z') { 1 } else { 6 };
    let fraction = &value[19..end];
    assert!(
        fraction.is_empty()
            || (fraction.starts_with('.')
                && fraction.len() > 1
                && fraction[1..].bytes().all(|b| b.is_ascii_digit()))
    );
}
fn decisions(raw: &[u8]) -> Vec<Value> {
    let text = std::str::from_utf8(raw).unwrap();
    let mut result = vec![];
    let mut metadata = false;
    for line in text.lines() {
        if line.starts_with("<!-- coven-checkpoint-") {
            metadata = true;
        } else if metadata && line.starts_with('{') {
            result.push(serde_json::from_str(line).unwrap());
            metadata = false;
        }
    }
    result
}

pub struct Bindings {
    substitutions: BTreeMap<String, String>,
}
impl Bindings {
    pub fn new(captured_root: &str, actual_root: &Path) -> Self {
        Self {
            substitutions: BTreeMap::from([(
                captured_root.into(),
                actual_root.to_str().unwrap().into(),
            )]),
        }
    }
    fn insert(&mut self, expected: &str, actual: &str) {
        assert!(!expected.is_empty());
        if let Some(previous) = self.substitutions.insert(expected.into(), actual.into()) {
            assert_eq!(previous, actual, "inconsistent metadata binding {expected}");
        }
    }
    pub fn text(&self, raw: &[u8]) -> Vec<u8> {
        let Ok(mut text) = String::from_utf8(raw.to_vec()) else {
            return raw.to_vec();
        };
        // Longer keys first prevents a root or revision prefix shadowing a slot.
        let mut pairs: Vec<_> = self.substitutions.iter().collect();
        pairs.sort_by_key(|(key, _)| std::cmp::Reverse(key.len()));
        for (expected, actual) in pairs {
            text = text.replace(expected, actual);
        }
        text.into_bytes()
    }
    pub fn metadata(&mut self, expected: &Files, actual: &Files) {
        assert_eq!(
            expected.keys().collect::<Vec<_>>(),
            actual.keys().collect::<Vec<_>>(),
            "complete workspace inventory"
        );
        for (name, raw) in expected {
            if name == "coven.json" {
                let e: Value = serde_json::from_slice(raw).unwrap();
                let a: Value = serde_json::from_slice(&actual[name]).unwrap();
                let value = a["created_at"].as_str().unwrap();
                clock(value);
                self.insert(e["created_at"].as_str().unwrap(), value);
            }
            if name.starts_with("checkpoints/") {
                let left = decisions(raw);
                let right = decisions(&actual[name]);
                assert_eq!(left.len(), right.len(), "decision slot count {name}");
                for (e, a) in left.iter().zip(&right) {
                    assert_eq!(
                        e.as_object().unwrap().keys().collect::<Vec<_>>(),
                        a.as_object().unwrap().keys().collect::<Vec<_>>()
                    );
                    for key in ["decision_id", "decided_at"] {
                        let value = a[key].as_str().unwrap();
                        if key == "decision_id" {
                            uuid(value, false);
                        } else {
                            clock(value);
                        }
                        self.insert(e[key].as_str().unwrap(), value);
                    }
                }
            }
            if name == "state/lead.json" {
                let e: Value = serde_json::from_slice(raw).unwrap();
                let a: Value = serde_json::from_slice(&actual[name]).unwrap();
                if !e.is_null() {
                    let value = a["set_at"].as_str().unwrap();
                    clock(value);
                    self.insert(e["set_at"].as_str().unwrap(), value);
                }
            }
            if name == "logs/events.jsonl" {
                let left = rows(raw);
                let right = rows(&actual[name]);
                assert_eq!(left.len(), right.len());
                for (e, a) in left.iter().zip(&right) {
                    assert_eq!(e["type"], a["type"]);
                    if e["type"] == "lead.set" {
                        // Historical lead metadata is nested in the event payload.
                        self.lead_slots(e, a);
                    }
                    if e["type"] == "lead.cleared" {
                        self.lead_slots(e, a);
                    }
                }
            }
            if name == "state/runtime-launch-control.json" {
                let e: Value = serde_json::from_slice(raw).unwrap();
                let a: Value = serde_json::from_slice(&actual[name]).unwrap();
                for key in ["workspace_id", "epoch_id"] {
                    let value = a[key].as_str().unwrap();
                    uuid(value, false);
                    self.insert(e[key].as_str().unwrap(), value);
                }
            }
        }
        for (name, raw) in expected {
            if name.starts_with("checkpoints/") {
                let checkpoint = Path::new(name).file_stem().unwrap().to_str().unwrap();
                let bound = self.text(raw);
                self.insert(&snapshot(checkpoint, raw), &snapshot(checkpoint, &bound));
            }
        }
    }
    fn lead_slots(&mut self, expected: &Value, actual: &Value) {
        if let (Some(e), Some(a)) = (expected.as_object(), actual.as_object()) {
            for (key, value) in e {
                if key == "set_at" {
                    let bound = a[key].as_str().unwrap();
                    clock(bound);
                    self.insert(value.as_str().unwrap(), bound);
                } else if value.is_object() {
                    self.lead_slots(value, &a[key]);
                }
            }
        }
    }
    pub fn workspace(&self, expected: &Files, actual: &Files, root: &Path) {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            expected.keys().collect::<Vec<_>>(),
            actual.keys().collect::<Vec<_>>()
        );
        for (name, raw) in expected {
            let mut bound = self.text(raw);
            if name == "state/runtime-launch-control.json" {
                let e: Value = serde_json::from_slice(raw).unwrap();
                assert_eq!(
                    e["location"]
                        .as_object()
                        .unwrap()
                        .keys()
                        .collect::<Vec<_>>(),
                    vec!["device", "inode", "root"]
                );
                let stat = fs::metadata(root).unwrap();
                let mut text = String::from_utf8(bound).unwrap();
                for (key, value) in [("device", stat.dev()), ("inode", stat.ino())] {
                    let slot = format!("\"{key}\":{}", e["location"][key].as_u64().unwrap());
                    assert_eq!(text.matches(&slot).count(), 1, "unique original stat slot");
                    text = text.replace(&slot, &format!("\"{key}\":{value}"));
                }
                bound = text.into_bytes();
                assert_eq!(bound, actual[name], "exact authority control bytes {name}");
            } else if name == "logs/events.jsonl" || name == "logs/messages.jsonl" {
                let mut left = rows(&bound);
                let right = rows(&actual[name]);
                assert_eq!(left.len(), right.len());
                for (e, a) in left.iter_mut().zip(&right) {
                    assert_eq!(
                        e.as_object().unwrap().keys().collect::<Vec<_>>(),
                        a.as_object().unwrap().keys().collect::<Vec<_>>()
                    );
                    if e.get("event_id").is_some() {
                        uuid(a["event_id"].as_str().unwrap(), true);
                        e["event_id"] = a["event_id"].clone();
                    }
                    clock(a["ts"].as_str().unwrap());
                    e["ts"] = a["ts"].clone();
                }
                assert_eq!(left, right, "complete history payload {name}");
            } else {
                // Binding is expected-side only. Arbitrary bytes, literal text,
                // checkpoint fields and all non-metadata outputs remain exact.
                assert_eq!(&bound, &actual[name], "exact workspace bytes {name}");
            }
            bound.clear();
        }
    }
    pub fn backend(&self, expected: &Files, actual: &Files) {
        assert_eq!(
            expected.keys().collect::<Vec<_>>(),
            actual.keys().collect::<Vec<_>>()
        );
        for (name, raw) in expected {
            if name == "runtime-fixture-calls.jsonl" {
                assert_eq!(
                    rows(&self.text(raw)),
                    rows(&actual[name]),
                    "ordered complete transport"
                );
            } else if name == "legacy-topology" {
                let text = std::str::from_utf8(raw).unwrap();
                let bound = text
                    .lines()
                    .map(|line| {
                        line.split('\t')
                            .map(|cell| {
                                let bytes: Vec<u8> = cell
                                    .as_bytes()
                                    .chunks_exact(2)
                                    .map(|p| {
                                        u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16)
                                            .unwrap()
                                    })
                                    .collect();
                                self.text(&bytes)
                                    .iter()
                                    .map(|b| format!("{b:02x}"))
                                    .collect::<String>()
                            })
                            .collect::<Vec<_>>()
                            .join("\t")
                            + "\n"
                    })
                    .collect::<String>();
                assert_eq!(
                    bound.as_bytes(),
                    actual[name],
                    "exact backend topology/handles/scripts"
                );
            } else {
                assert_eq!(self.text(raw), actual[name], "backend file {name}");
            }
        }
    }
}

pub fn corpus() -> Value {
    let raw = include_bytes!("../retirement/fixtures/integration_lifecycle_legacy.json");
    let proof_raw =
        include_bytes!("../retirement/fixtures/integration_lifecycle_legacy_provenance.json");
    assert_eq!(
        sha(raw),
        "a18d6d62ff8b4dad978545f1f241987afe21c4435ca1d73ba1b27b340b6a97e5"
    );
    assert_eq!(
        sha(proof_raw),
        "f6f09133d41f10b47708af92666e1d35b3380c596a81ea6f329c371ecd1149f2"
    );
    let corpus: Value = serde_json::from_slice(raw).unwrap();
    let proof: Value = serde_json::from_slice(proof_raw).unwrap();
    assert_eq!(proof["corpus_sha256"], sha(raw));
    assert_eq!(corpus["cases"], proof["case_ids"]);
    assert_eq!(
        corpus["historical_commit"],
        "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
    );
    assert_eq!(
        proof["source_sha256"]
            .as_object()
            .unwrap()
            .keys()
            .filter(|p| p.starts_with("runner/"))
            .count(),
        25
    );
    assert_eq!(corpus["cases"].as_array().unwrap().len(), 53);
    assert_eq!(corpus["steps"].as_array().unwrap().len(), 151);
    assert_eq!(corpus["failures"].as_array().unwrap().len(), 10);
    assert_eq!(
        sha(include_bytes!("legacy_backend_fixture.rs")),
        proof["source_sha256"]["tests/support/legacy_backend_fixture.rs"]
    );
    assert_eq!(
        sha(&blob(&corpus["original_stdout"])),
        corpus["original_stdout"]["sha256"]
    );
    // Each complete blob is checked before any binding; the whole corpus and
    // provenance pins cover ordered routes, inputs, original profiles and sources.
    for step in corpus["steps"].as_array().unwrap() {
        for key in ["input", "stdout", "stderr"] {
            blob(&step[key]);
        }
        for key in ["before", "after", "backend_before", "backend_after"] {
            frozen(&step[key]);
        }
    }
    for failure in corpus["failures"].as_array().unwrap() {
        for key in ["stdout", "stderr"] {
            blob(&failure[key]);
        }
        for key in ["before", "after", "backend_before", "backend_after"] {
            frozen(&failure[key]);
        }
    }
    corpus
}
