//! Complete historical inspection matrix; current execution is native only.
#[path = "integration_execution_inspection_io.rs"]
mod io;
use coven::values::{self, Number, Profile, Value};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::Write,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const PIN: &str = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252";
const CORPUS: &[u8] =
    include_bytes!("../retirement/fixtures/integration_execution_inspection.json");
const PROOF: &[u8] =
    include_bytes!("../retirement/fixtures/integration_execution_inspection_provenance.json");
const REFERENCE: &str = "ab5e15f64315d33789755914d20f9382bd9904838f084cfea11a25879527fa86";
const PROOF_REFERENCE: &str = "f1ba6f38c6ea23779c30be2822ea5ba972c20a2561a066b66a02cc233fb029af";
const NAME: &str = "python_execution_inspection_cli_parity";
const SDK_REQUEST: &str = "COVEN_TEST_EXECUTION_INSPECTION_SDK_REQUEST";
const SDK_RESULT: &str = "COVEN_TEST_EXECUTION_INSPECTION_SDK_RESULT";
const SDK_PARENT: &str = "COVEN_TEST_EXECUTION_INSPECTION_SDK_PARENT";

#[derive(Deserialize)]
struct Case {
    id: String,
    argv: Vec<io::Binding>,
    cwd: io::Binding,
    code: i32,
    category: String,
    profile: Option<String>,
    diagnostic: Option<String>,
    contains: Option<String>,
    compact: bool,
    before: String,
    after: String,
    hold_lock: bool,
    sdk: Option<serde_json::Value>,
    stdin: String,
    environment: serde_json::Value,
    python_exit: i32,
    stdout: String,
    stderr: String,
    canonical: Option<String>,
    diagnostic_paths: Option<Vec<Vec<Step>>>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(untagged)]
enum Step {
    Key(String),
    Index(usize),
}

#[derive(Deserialize)]
struct Seam {
    id: String,
    before: String,
    after: String,
    callback_source: String,
    disposition: String,
    native_owner_gates: Vec<String>,
}

#[derive(Deserialize)]
struct Guard {
    id: String,
    argv: Vec<io::Binding>,
    cwd: io::Binding,
    before: String,
    after: String,
    stdin: String,
    source_expression_sha256: String,
    disposition: String,
}

#[derive(Deserialize)]
struct Corpus {
    schema_version: u32,
    historical_commit: String,
    cases: Vec<Case>,
    seams: Vec<Seam>,
    guards: Vec<Guard>,
    blobs: BTreeMap<String, io::Recipe>,
    nodes: BTreeMap<String, io::Node>,
    trees: BTreeMap<String, Vec<String>>,
    counts: BTreeMap<String, usize>,
    diagnostics: BTreeMap<String, Vec<String>>,
    missing_lock: String,
    summary: serde_json::Value,
    summary_stdout: String,
}

#[derive(Deserialize)]
struct Proof {
    schema_version: u32,
    historical_commit: String,
    corpus_sha256: String,
    source_sha256: BTreeMap<String, String>,
    case_ids: Vec<String>,
    seam_ids: Vec<String>,
    guard_ids: Vec<String>,
    counts: BTreeMap<String, usize>,
    repeats: usize,
    complete_bound_capture_equal: bool,
    candidate_outputs_used: bool,
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_object().and_then(|object| object.get(key))
}
fn string(value: &Value) -> &str {
    value.as_str().unwrap()
}
fn at<'a>(mut value: &'a Value, path: &[Step]) -> &'a Value {
    for step in path {
        value = match step {
            Step::Key(key) => field(value, key).unwrap(),
            Step::Index(index) => &value.as_array().unwrap()[*index],
        };
    }
    value
}

// Independent presentation/canonical encoder for this fixed corpus. Its only
// fractional witnesses are literal 1.0 and signed zero. No production encoder
// supplies expected digests, whitespace, escaping, or number normalization.
fn encode(value: &Value, pretty: bool, canonical: bool) -> Vec<u8> {
    fn quoted(text: &str, ascii: bool) -> String {
        let text = serde_json::to_string(text).unwrap();
        if ascii { io::ascii(&text) } else { text }
    }
    fn render(value: &Value, depth: usize, pretty: bool, canonical: bool, out: &mut String) {
        match value {
            Value::Null => out.push_str("null"),
            Value::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Value::String(value) => out.push_str(&quoted(value, !canonical)),
            Value::Number(Number::Integer(value)) => out.push_str(value.as_str()),
            Value::Number(Number::Float(value)) => {
                let number = value.value();
                out.push_str(if number == 1.0 {
                    "1.0"
                } else if number == 0.0 && number.is_sign_negative() {
                    "-0.0"
                } else if number == 0.0 {
                    "0.0"
                } else {
                    panic!("unexpected fractional witness in fixed inspection corpus")
                });
            }
            Value::Array(items) => {
                out.push('[');
                for (index, value) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    if pretty {
                        out.push('\n');
                        out.push_str(&"  ".repeat(depth + 1));
                    }
                    render(value, depth + 1, pretty, canonical, out);
                }
                if pretty && !items.is_empty() {
                    out.push('\n');
                    out.push_str(&"  ".repeat(depth));
                }
                out.push(']');
            }
            Value::Object(object) => {
                let mut entries = object.entries().iter().collect::<Vec<_>>();
                if canonical {
                    entries.sort_by(|a, b| a.0.cmp(&b.0));
                }
                out.push('{');
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    if pretty {
                        out.push('\n');
                        out.push_str(&"  ".repeat(depth + 1));
                    }
                    out.push_str(&quoted(key, !canonical));
                    out.push(':');
                    if pretty {
                        out.push(' ');
                    }
                    render(value, depth + 1, pretty, canonical, out);
                }
                if pretty && !entries.is_empty() {
                    out.push('\n');
                    out.push_str(&"  ".repeat(depth));
                }
                out.push('}');
            }
        }
    }
    let mut out = String::new();
    render(value, 0, pretty, canonical, &mut out);
    out.into_bytes()
}

fn diagnostic_paths(value: &Value, missing_lock: &str) -> Vec<Vec<Step>> {
    let mut paths = Vec::new();
    for key in ["execution", "source_assessment"] {
        if let Some(Value::String(text)) = field(value, key).and_then(|item| field(item, "error")) {
            if text != missing_lock {
                paths.push(vec![Step::Key(key.into()), Step::Key("error".into())]);
            }
        }
    }
    let mut record = |item: &Value, mut path: Vec<Step>| {
        if let Some(binding) = field(item, "source_binding") {
            if field(binding, "status").and_then(Value::as_str) == Some("source_unavailable") {
                if let Some(Value::String(reason)) = field(binding, "reason") {
                    if reason != missing_lock {
                        path.extend([
                            Step::Key("source_binding".into()),
                            Step::Key("reason".into()),
                        ]);
                        paths.push(path);
                    }
                }
            }
        }
    };
    for key in ["attempt", "graph"] {
        if let Some(item @ Value::Object(_)) = field(value, key) {
            record(item, vec![Step::Key(key.into())]);
        }
    }
    for key in ["enrollments", "attempts", "graphs"] {
        if let Some(items) = field(value, key).and_then(Value::as_array) {
            for (index, item) in items.iter().enumerate() {
                record(item, vec![Step::Key(key.into()), Step::Index(index)]);
            }
        }
    }
    paths.sort();
    paths
}

fn replace(value: &Value, path: &[Step], replacement: &Value) -> Value {
    let Some((step, rest)) = path.split_first() else {
        return replacement.clone();
    };
    match (value, step) {
        (Value::Object(object), Step::Key(key)) => Value::object(
            object
                .entries()
                .iter()
                .map(|(name, value)| {
                    (
                        name.clone(),
                        if name == key {
                            replace(value, rest, replacement)
                        } else {
                            value.clone()
                        },
                    )
                })
                .collect(),
        )
        .unwrap(),
        (Value::Array(items), Step::Index(index)) => Value::Array(
            items
                .iter()
                .enumerate()
                .map(|(position, value)| {
                    if position == *index {
                        replace(value, rest, replacement)
                    } else {
                        value.clone()
                    }
                })
                .collect(),
        ),
        _ => panic!("invalid captured diagnostic slot"),
    }
}

fn consistent(value: &Value, missing: &str) {
    if let Some(assessment) = field(value, "source_assessment") {
        let error = field(assessment, "error").unwrap();
        let coordinated = match field(assessment, "coordinated").unwrap() {
            Value::Bool(value) => *value,
            _ => panic!("coordinated is not boolean"),
        };
        assert_eq!(coordinated, matches!(error, Value::Null));
        if !matches!(error, Value::Null) {
            assert!(matches!(field(assessment, "revision"), Some(Value::Null)));
            for path in diagnostic_paths(value, missing) {
                if path.last() == Some(&Step::Key("reason".into())) {
                    assert_eq!(string(at(value, &path)), string(error));
                }
            }
            for key in ["enrollments", "attempts", "graphs"] {
                if let Some(items) = field(value, key).and_then(Value::as_array) {
                    for item in items {
                        let binding = field(item, "source_binding").unwrap().as_object().unwrap();
                        assert_eq!(binding.entries().len(), 2);
                        assert_eq!(
                            binding.get("status").unwrap().as_str(),
                            Some("source_unavailable")
                        );
                        assert_eq!(binding.get("reason").unwrap().as_str(), error.as_str());
                    }
                }
            }
            if let Some(attempt) = field(value, "attempt") {
                let binding = field(attempt, "source_binding")
                    .unwrap()
                    .as_object()
                    .unwrap();
                assert_eq!(binding.entries().len(), 2);
                assert_eq!(
                    binding.get("status").unwrap().as_str(),
                    Some("source_unavailable")
                );
                assert_eq!(binding.get("reason").unwrap().as_str(), error.as_str());
            }
        }
    }
}

fn compare(corpus: &Corpus, case: &Case, actual: &[u8]) {
    assert!(
        actual.is_ascii() && actual.ends_with(b"\n") && !actual.ends_with(b"\n\n"),
        "{} ASCII/single-newline delivery",
        case.id
    );
    let actual_value = values::parse(actual, Profile::Authority).unwrap();
    if case.compact {
        assert!(
            !actual[..actual.len() - 1].contains(&b'\n'),
            "{} compact output",
            case.id
        );
    } else {
        let mut pretty = encode(&actual_value, true, false);
        pretty.push(b'\n');
        assert!(
            actual == pretty.as_slice(),
            "{} complete Python-compatible pretty presentation",
            case.id
        );
    }
    consistent(&actual_value, &corpus.missing_lock);
    let expected_raw = io::bytes(&corpus.blobs, case.canonical.as_ref().unwrap());
    let mut expected = values::parse(&expected_raw, Profile::Authority).unwrap();
    assert!(
        encode(&expected, false, true) == expected_raw,
        "frozen expected types/numbers must survive losslessly before binding"
    );
    if let Some(category) = &case.diagnostic {
        let mut paths = case.diagnostic_paths.as_ref().unwrap().clone();
        paths.sort();
        assert!(!paths.is_empty());
        assert_eq!(diagnostic_paths(&actual_value, &corpus.missing_lock), paths);
        let prefix = match category.as_str() {
            "authority" => "",
            "source" => "Current source could not be assessed: ",
            "coordination" | "marker" => "Coordinated source assessment unavailable: ",
            _ => panic!("unknown diagnostic category"),
        };
        for path in paths {
            let actual = at(&actual_value, &path);
            let text = string(actual);
            assert!(!text.is_empty() && text.len() <= 4096);
            let code = text
                .strip_prefix(prefix)
                .expect("explicit native diagnostic prefix");
            assert!(
                corpus.diagnostics[category]
                    .iter()
                    .any(|allowed| allowed == code),
                "{} undocumented diagnostic: {code}",
                case.id
            );
            if matches!(category.as_str(), "source" | "marker") {
                assert!(
                    string(at(&expected, &path))
                        .starts_with("Current source could not be assessed:")
                );
            }
            if category == "coordination" {
                assert!(
                    string(at(&expected, &path))
                        .starts_with("Coordinated source assessment unavailable:")
                );
            }
            // Bind ONLY a structurally whitelisted expected exception slot.
            // Actual output, operator text, digests, source revisions and UUIDs
            // are never normalized or copied into golden protocol templates.
            expected = replace(&expected, &path, actual);
        }
    }
    let actual = encode(&actual_value, false, true);
    let expected = encode(&expected, false, true);
    assert!(
        actual == expected,
        "{} complete typed report differs: native {} bytes {}, historical {} bytes {}",
        case.id,
        actual.len(),
        io::sha(&actual),
        expected.len(),
        io::sha(&expected)
    );
}

fn error_code(case: &Case) -> Option<&'static str> {
    match case.contains.as_deref()? {
        "Invalid task ID" => Some("invalid_execution_identifier"),
        "explicit execution upgrade" => Some("execution_upgrade_required"),
        "Invalid graph revision" => Some("invalid_execution_graph_revision"),
        "Unknown attempt ID" => Some("unknown_execution_attempt_id"),
        "Unknown graph revision" => Some("unknown_execution_graph_revision"),
        "accepts one optional graph revision" => Some("invalid_execution_graph_inspect_arguments"),
        "Invalid" => Some(if case.sdk.as_ref().unwrap()["kind"] == "attempt" {
            "invalid_execution_attempt_id"
        } else {
            "invalid_execution_graph_revision"
        }),
        _ => None,
    }
}

fn resolve_sdk(value: &serde_json::Value, root: &Path) -> serde_json::Value {
    let mut value = value.clone();
    if let Some(workspace) = value.get_mut("workspace") {
        let binding: io::Binding = serde_json::from_value(workspace.clone()).unwrap();
        *workspace = serde_json::json!(binding.resolve(root));
    }
    if let Some(items) = value
        .get_mut("items")
        .and_then(serde_json::Value::as_array_mut)
    {
        for item in items {
            let binding: io::Binding = serde_json::from_value(item.clone()).unwrap();
            *item = serde_json::json!(binding.resolve(root));
        }
    }
    value
}

fn sdk_child() -> bool {
    let Some(request) = std::env::var_os(SDK_REQUEST) else {
        return false;
    };
    assert_eq!(
        std::env::var(SDK_PARENT).unwrap().parse::<u32>().unwrap(),
        unsafe { libc::getppid() } as u32
    );
    assert_eq!(
        std::env::args().skip(1).collect::<Vec<_>>(),
        vec![
            "--exact".to_owned(),
            NAME.to_owned(),
            "--nocapture".to_owned()
        ]
    );
    let request = PathBuf::from(request);
    let destination = PathBuf::from(std::env::var_os(SDK_RESULT).unwrap());
    assert_eq!(request.parent(), destination.parent());
    assert_eq!(request.file_name().unwrap(), "sdk-request.json");
    assert_eq!(destination.file_name().unwrap(), "sdk-result");
    let spec: serde_json::Value = serde_json::from_slice(&fs::read(request).unwrap()).unwrap();
    let json = spec["json"].as_bool().unwrap();
    let items = spec
        .get("items")
        .map(|items| {
            items
                .as_array()
                .unwrap()
                .iter()
                .map(|item| PathBuf::from(item.as_str().unwrap()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let output = match spec["kind"].as_str().unwrap() {
        "execution" => coven::execution::inspect_arguments(
            Path::new(spec["workspace"].as_str().unwrap()),
            json,
        ),
        "list" => coven::execution::attempt_list_arguments(
            Path::new(spec["workspace"].as_str().unwrap()),
            spec["task"].as_str(),
            json,
        ),
        "attempt" => coven::execution::attempt_inspect_arguments(&items, json),
        "graph" => coven::execution::graph_inspect_arguments(&items, json),
        "export" => coven::execution::graph_export_arguments(&items, json),
        _ => panic!("unknown captured SDK route"),
    };
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .unwrap();
    match output {
        Ok(output) => {
            assert_eq!(output.exit_code, 0);
            assert!(output.warnings.is_empty());
            assert!(!output.stdout.ends_with('\n'));
            file.write_all(b"O").unwrap();
            file.write_all(output.stdout.as_bytes()).unwrap();
            file.write_all(b"\n").unwrap();
        }
        Err(error) => {
            file.write_all(b"E").unwrap();
            file.write_all(error.code().as_bytes()).unwrap();
        }
    }
    true
}

fn gates(corpus: &Corpus, proof: &Proof) {
    let sources = [
        include_str!("../../src/execution/inspection/tests.rs"),
        include_str!("../../src/execution/source/tests.rs"),
        include_str!("../../src/execution/inspection/projection/tests.rs"),
    ];
    let mut ids = Vec::new();
    for seam in &corpus.seams {
        assert_eq!(seam.before, seam.after);
        assert!(corpus.trees.contains_key(&seam.before));
        assert!(!io::bytes(&corpus.blobs, &seam.callback_source).is_empty());
        assert!(seam.disposition.starts_with("historical Python-only"));
        assert!(!seam.native_owner_gates.is_empty());
        for gate in &seam.native_owner_gates {
            assert!(
                sources
                    .iter()
                    .any(|source| source
                        .contains(&format!("fn {}(", gate.rsplit("::").next().unwrap()))),
                "retained native owner gate: {gate}"
            );
        }
        ids.push(seam.id.clone());
    }
    assert_eq!(ids, proof.seam_ids);
    assert_eq!(ids.len(), 5);
    for gate in corpus.summary["owner_unit_gates"].as_array().unwrap() {
        let gate = gate.as_str().unwrap();
        assert!(
            sources.iter().any(
                |source| source.contains(&format!("fn {}(", gate.rsplit("::").next().unwrap()))
            ),
            "retained native gate: {gate}"
        );
    }
}

pub fn run() {
    if sdk_child() {
        return;
    }
    assert_eq!(io::sha(CORPUS), REFERENCE);
    assert_eq!(io::sha(PROOF), PROOF_REFERENCE);
    let corpus: Corpus = serde_json::from_slice(CORPUS).unwrap();
    let proof: Proof = serde_json::from_slice(PROOF).unwrap();
    assert_eq!(corpus.schema_version, 1);
    assert_eq!(proof.schema_version, 1);
    assert_eq!(corpus.historical_commit, PIN);
    assert_eq!(proof.historical_commit, PIN);
    assert_eq!(proof.corpus_sha256, REFERENCE);
    assert_eq!(proof.repeats, 2);
    assert!(proof.complete_bound_capture_equal);
    assert!(!proof.candidate_outputs_used);
    assert_eq!(
        proof
            .source_sha256
            .keys()
            .filter(|path| path.starts_with("runner/") && path.ends_with(".py"))
            .count(),
        25
    );
    let counts: BTreeMap<String, usize> = BTreeMap::from([
        ("routes".into(), 405),
        ("precedence".into(), 8),
        ("export_independence".into(), 24),
        ("busy_lock".into(), 1),
        ("parser".into(), 58),
        ("filter".into(), 5),
        ("selectors".into(), 3),
        ("native_profile_refusals".into(), 30),
    ]);
    assert_eq!(corpus.counts, counts);
    assert_eq!(proof.counts, counts);
    assert_eq!(corpus.cases.len(), 534);
    assert_eq!(
        corpus.cases.iter().map(|case| &case.id).collect::<Vec<_>>(),
        proof.case_ids.iter().collect::<Vec<_>>()
    );
    assert_eq!(proof.case_ids.iter().collect::<BTreeSet<_>>().len(), 534);
    assert_eq!(corpus.summary["cli_cases"], 534);
    assert_eq!(corpus.summary["cases"], 539);
    assert_eq!(corpus.summary["categories"]["oracle_state_machine"], 5);
    for (category, count) in &counts {
        assert_eq!(
            corpus.summary["categories"][category].as_u64().unwrap() as usize,
            *count
        );
    }
    assert!(corpus.summary["failures"].as_array().unwrap().is_empty());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&io::bytes(
            &corpus.blobs,
            &corpus.summary_stdout
        ))
        .unwrap(),
        corpus.summary
    );
    for key in corpus.blobs.keys() {
        io::bytes(&corpus.blobs, key);
    }
    for (key, node) in &corpus.nodes {
        assert_eq!(io::sha(&io::metadata_bytes(node)), *key);
    }
    for (key, tree) in &corpus.trees {
        assert_eq!(io::sha(&io::metadata_bytes(tree)), *key);
    }
    gates(&corpus, &proof);
    let run = io::disk_run();
    let mut actual = BTreeMap::<String, usize>::new();
    let mut sdk_count = 0;
    for case in &corpus.cases {
        assert_eq!(case.before, case.after);
        assert_eq!(case.python_exit, case.code);
        assert!(io::bytes(&corpus.blobs, &case.stdin).is_empty());
        assert_eq!(case.environment["PATH"], "");
        assert_eq!(case.environment["PYTHONPATH"], "");
        assert_eq!(case.environment.as_object().unwrap().len(), 6);
        assert_eq!(case.environment["LANG"], "C.UTF-8");
        assert_eq!(case.environment["COVEN_MULTIPLEXER"], "");
        assert_eq!(case.environment["PYTHONDONTWRITEBYTECODE"], "1");
        assert_eq!(case.environment["TMPDIR"]["fixture_parent_relative"], "");
        // Retain complete historical stdout/stderr, including language-specific
        // parser/help text. Native parser errors/help preserve the original
        // explicit cross-language disposition, never become Python goldens.
        let historical_out = io::bytes(&corpus.blobs, &case.stdout);
        let historical_err = io::bytes(&corpus.blobs, &case.stderr);
        if case.code != 0 {
            assert!(historical_out.is_empty());
            if let Some(contains) = &case.contains {
                assert!(String::from_utf8_lossy(&historical_err).contains(contains));
            }
        }
        let directory = run.child();
        let root = directory.path().join("tree");
        io::install(
            &corpus.nodes,
            &corpus.trees[&case.before],
            &corpus.blobs,
            &root,
        );
        let _held = case.hold_lock.then(|| {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(root.join("busy/state/.workspace.lock"))
                .unwrap();
            assert_eq!(
                unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                0
            );
            file
        });
        let before = io::inventory(&root);
        if let Some(spec) = &case.sdk {
            let request = directory.path().join("sdk-request.json");
            let result = directory.path().join("sdk-result");
            fs::write(
                &request,
                serde_json::to_vec(&resolve_sdk(spec, &root)).unwrap(),
            )
            .unwrap();
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", NAME, "--nocapture"])
                .current_dir(case.cwd.resolve(&root));
            io::environment(&mut command, directory.path());
            command
                .env(SDK_REQUEST, request)
                .env(SDK_RESULT, &result)
                .env(SDK_PARENT, std::process::id().to_string());
            let (status, out, err, elapsed) =
                io::execute(command, &directory.path().join("sdk"), 12, Some(&result));
            assert!(
                status.success(),
                "{} SDK child: {:?} {:?}",
                case.id,
                out,
                err
            );
            assert!(
                elapsed < Duration::from_secs(if case.category == "busy_lock" { 7 } else { 5 })
            );
            let result = fs::read(result).unwrap();
            if case.profile.is_some() || case.code != 0 {
                assert_eq!(result.first(), Some(&b'E'), "{} SDK must refuse", case.id);
                if let Some(profile) = &case.profile {
                    assert_eq!(&result[1..], profile.as_bytes());
                }
                if let Some(code) = error_code(case) {
                    assert_eq!(&result[1..], code.as_bytes(), "{} SDK precedence", case.id);
                }
            } else {
                assert_eq!(result.first(), Some(&b'O'));
                compare(&corpus, case, &result[1..]);
            }
            assert!(
                io::inventory(&root) == before,
                "{} SDK changed complete root/evidence/absent locks",
                case.id
            );
            sdk_count += 1;
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_coven"));
        command
            .args(case.argv.iter().map(|arg| arg.resolve(&root)))
            .current_dir(case.cwd.resolve(&root));
        io::environment(&mut command, directory.path());
        let (status, out, err, elapsed) =
            io::execute(command, &directory.path().join("cli"), 12, None);
        assert!(
            elapsed < Duration::from_secs(if case.category == "busy_lock" { 7 } else { 5 }),
            "{} bounded read",
            case.id
        );
        assert_eq!(
            status.code(),
            Some(if case.profile.is_some() { 1 } else { case.code }),
            "{}: {:?} {:?}",
            case.id,
            out,
            err
        );
        if let Some(profile) = &case.profile {
            assert!(out.is_empty());
            assert_eq!(err, format!("[ERROR] {profile}\n").as_bytes());
        } else if case.code != 0 {
            assert!(out.is_empty());
            assert!(!err.is_empty());
            if let Some(code) = error_code(case) {
                assert_eq!(
                    err,
                    format!("[ERROR] {code}\n").as_bytes(),
                    "{} CLI precedence",
                    case.id
                );
            }
        } else if case.canonical.is_some() {
            assert!(err.is_empty());
            compare(&corpus, case, &out);
        } else {
            assert!(
                out.is_ascii() && !out.is_empty() && err.is_empty(),
                "{} native help presentation",
                case.id
            );
        }
        assert!(
            io::inventory(&root) == before,
            "{} CLI changed namespace/bytes/mode/inode/mtime/absent locks",
            case.id
        );
        *actual.entry(case.category.clone()).or_default() += 1;
    }
    assert_eq!(actual, counts);
    assert_eq!(sdk_count, 515);
    assert_eq!(corpus.guards.len(), 8);
    assert_eq!(
        corpus
            .guards
            .iter()
            .map(|guard| &guard.id)
            .collect::<Vec<_>>(),
        proof.guard_ids.iter().collect::<Vec<_>>()
    );
    for guard in &corpus.guards {
        assert_eq!(guard.before, guard.after);
        assert!(io::bytes(&corpus.blobs, &guard.stdin).is_empty());
        assert_eq!(guard.source_expression_sha256.len(), 64);
        assert!(guard.disposition.starts_with("original native-only"));
        let directory = run.child();
        let root = directory.path().join("tree");
        io::install(
            &corpus.nodes,
            &corpus.trees[&guard.before],
            &corpus.blobs,
            &root,
        );
        let before = io::inventory(&root);
        let mut command = Command::new(env!("CARGO_BIN_EXE_coven"));
        command
            .args(guard.argv.iter().map(|arg| arg.resolve(&root)))
            .current_dir(guard.cwd.resolve(&root));
        io::environment(&mut command, directory.path());
        let (status, out, _, _) = io::execute(command, &directory.path().join("guard"), 5, None);
        assert!(
            status.code().is_some_and(|code| code != 0) && out.is_empty(),
            "{} actual native authoring guard",
            guard.id
        );
        assert!(
            io::inventory(&root) == before,
            "{} authoring guard changed complete root",
            guard.id
        );
    }
    drop(run);
    println!(
        "534 original CLI cases + 8 actual native authoring guards; {sdk_count} SDK checks; {actual:?}; 5 historical-only private seams with retained native unit prerequisites"
    );
}
