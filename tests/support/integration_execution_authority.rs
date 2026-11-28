//! All original v1/v2 history matrices, captured independently from a6ab8bf.
//! Manifest JSON contains recipes/metadata only; authority JSON never passes
//! through serde_json (which would erase arbitrary integers and signed zero).
use base64::{Engine, engine::general_purpose::STANDARD};
use coven::values::{self, Profile};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
        process::CommandExt,
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

const PIN: &str = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252";
const SDK_WORKSPACE: &str = "COVEN_TEST_EXECUTION_AUTHORITY_SDK_WORKSPACE";
const SDK_RESULT: &str = "COVEN_TEST_EXECUTION_AUTHORITY_SDK_RESULT";
const SDK_PARENT: &str = "COVEN_TEST_EXECUTION_AUTHORITY_SDK_PARENT";
const OUTPUT_LIMIT: u64 = 32 * 1024 * 1024 + 1;

#[derive(Deserialize)]
#[serde(untagged)]
enum Segment {
    Literal { literal: String },
    Repeat { repeat: String, count: usize },
}

#[derive(Deserialize)]
struct Recipe {
    bytes: usize,
    segments: Vec<Segment>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Binding {
    Root { root_relative: PathBuf },
    Literal { literal: String },
}

impl Binding {
    fn resolve(&self, root: &Path) -> PathBuf {
        match self {
            Self::Root { root_relative } => {
                relative(root_relative);
                root.join(root_relative)
            }
            Self::Literal { literal } => PathBuf::from(literal),
        }
    }
}

#[derive(Deserialize)]
struct Node {
    path: PathBuf,
    mode: u32,
    kind: String,
    blob: Option<String>,
    target: Option<Binding>,
}

#[derive(Deserialize)]
struct Case {
    id: String,
    workspace: PathBuf,
    category: String,
    accepted: bool,
    profile: bool,
    no_python: bool,
    hold_workspace_lock: bool,
    argv: Vec<serde_json::Value>,
    stdin: String,
    cwd: Binding,
    environment: serde_json::Value,
    before: String,
    after: String,
    effects: BTreeMap<String, String>,
    historical_check: serde_json::Value,
    python_report_canonical: Option<String>,
    python_stdout: String,
    python_stderr: String,
    python_exception: Option<serde_json::Value>,
    native_error_contains: Option<String>,
    native_contract: String,
    sdk_contract: String,
}

#[derive(Deserialize)]
struct Corpus {
    schema_version: u32,
    historical_commit: String,
    family: String,
    counts: BTreeMap<String, usize>,
    cases: Vec<Case>,
    blobs: BTreeMap<String, Recipe>,
    nodes: BTreeMap<String, Node>,
    trees: BTreeMap<String, Vec<String>>,
    original_summary_stdout: String,
}

#[derive(Deserialize)]
struct Provenance {
    schema_version: u32,
    historical_commit: String,
    corpus_sha256: String,
    source_sha256: BTreeMap<String, String>,
    case_ids: Vec<String>,
    counts: BTreeMap<String, usize>,
    repeats: usize,
    complete_capture_byte_equal: bool,
}

fn sha(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

fn child_stream(raw: &[u8]) -> String {
    let end = raw.len().min(8192);
    format!(
        "{} bytes sha256={}\n{}{}",
        raw.len(),
        sha(raw),
        String::from_utf8_lossy(&raw[..end]),
        if end < raw.len() { "\n[truncated]" } else { "" }
    )
}

fn exact(actual: &[u8], expected: Vec<u8>, context: &str) {
    assert!(
        actual == expected.as_slice(),
        "{context}: complete bytes differ; actual {} bytes {}, historical {} bytes {}",
        actual.len(),
        sha(actual),
        expected.len(),
        sha(&expected)
    );
}

fn relative(path: &Path) {
    assert!(
        path.components()
            .all(|component| matches!(component, Component::Normal(_))),
        "unsafe fixture path: {path:?}"
    );
}

impl Corpus {
    fn bytes(&self, key: &str) -> Vec<u8> {
        let recipe = &self.blobs[key];
        // Historical ASCII output can exceed the native output cap. Its recipe
        // is still complete independent evidence, never a candidate-derived hash.
        assert!(recipe.bytes <= 128 * 1024 * 1024);
        let mut bytes = Vec::with_capacity(recipe.bytes);
        for segment in &recipe.segments {
            match segment {
                Segment::Literal { literal } => bytes.extend(STANDARD.decode(literal).unwrap()),
                Segment::Repeat { repeat, count } => {
                    let unit = STANDARD.decode(repeat).unwrap();
                    assert!(!unit.is_empty());
                    let length = unit.len().checked_mul(*count).unwrap();
                    assert!(length <= recipe.bytes.saturating_sub(bytes.len()));
                    if unit.len() == 1 {
                        bytes.resize(bytes.len() + length, unit[0]);
                    } else {
                        bytes.extend_from_slice(&unit.repeat(*count));
                    }
                }
            }
            assert!(bytes.len() <= recipe.bytes);
        }
        assert_eq!(bytes.len(), recipe.bytes);
        assert_eq!(sha(&bytes), key, "independent historical byte recipe");
        bytes
    }

    fn install(&self, tree: &str, root: &Path) {
        let mut paths = BTreeSet::new();
        for key in &self.trees[tree] {
            let node = &self.nodes[key];
            relative(&node.path);
            assert!(paths.insert(node.path.clone()));
            let path = root.join(&node.path);
            match node.kind.as_str() {
                "directory" => fs::create_dir(&path).unwrap(),
                "file" => fs::write(&path, self.bytes(node.blob.as_ref().unwrap())).unwrap(),
                "symlink" => {
                    symlink(node.target.as_ref().unwrap().resolve(root), &path).unwrap();
                }
                "fifo" => {
                    let name = CString::new(path.as_os_str().as_bytes()).unwrap();
                    assert_eq!(
                        unsafe { libc::mkfifo(name.as_ptr(), node.mode as libc::mode_t) },
                        0
                    );
                }
                kind => panic!("unrecognized historical object: {kind}"),
            }
            if node.kind != "symlink" {
                fs::set_permissions(&path, fs::Permissions::from_mode(node.mode)).unwrap();
            }
        }
        assert!(paths.contains(Path::new("")));
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Identity {
    mode: u32,
    inode: u64,
    device: u64,
    modified: (i64, i64),
    evidence: String,
}

fn inventory(root: &Path) -> BTreeMap<PathBuf, Identity> {
    fn visit(root: &Path, path: &Path, result: &mut BTreeMap<PathBuf, Identity>) {
        let metadata = fs::symlink_metadata(path).unwrap();
        let kind = metadata.file_type();
        let evidence = if kind.is_symlink() {
            format!("symlink:{:?}", fs::read_link(path).unwrap())
        } else if kind.is_dir() {
            "directory".to_owned()
        } else if kind.is_file() {
            let mut file = File::open(path).unwrap();
            let mut digest = Sha256::new();
            let mut buffer = [0_u8; 65536];
            loop {
                let length = file.read(&mut buffer).unwrap();
                if length == 0 {
                    break;
                }
                digest.update(&buffer[..length]);
            }
            format!("file:{}:{:x}", metadata.len(), digest.finalize())
        } else {
            assert!(kind.is_fifo());
            format!("fifo:{}", metadata.rdev())
        };
        result.insert(
            path.strip_prefix(root).unwrap().to_path_buf(),
            Identity {
                mode: metadata.mode(),
                inode: metadata.ino(),
                device: metadata.dev(),
                modified: (metadata.mtime(), metadata.mtime_nsec()),
                evidence,
            },
        );
        if kind.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                visit(root, &entry.unwrap().path(), result);
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(root, root, &mut result);
    result
}

struct OwnedDirectory(Option<tempfile::TempDir>);

impl OwnedDirectory {
    fn path(&self) -> &Path {
        self.0.as_ref().unwrap().path()
    }
}

impl Drop for OwnedDirectory {
    fn drop(&mut self) {
        if let Some(directory) = self.0.take() {
            let path = directory.path().to_path_buf();
            if let Err(error) = directory.close() {
                eprintln!("execution fixture cleanup failed for {path:?}: {error}");
                assert!(std::thread::panicking(), "owned fixture cleanup failed");
            }
        }
    }
}

fn disk_run() -> OwnedDirectory {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache"))
        .join("agent-test-runs")
        .canonicalize()
        .expect("parent must provide the disk-backed agent-test-runs cache");
    assert!(!cache.starts_with("/tmp") && !cache.starts_with("/dev/shm"));
    #[cfg(target_os = "linux")]
    {
        let path = CString::new(cache.as_os_str().as_bytes()).unwrap();
        let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(unsafe { libc::statfs(path.as_ptr(), info.as_mut_ptr()) }, 0);
        let info = unsafe { info.assume_init() };
        assert_ne!(info.f_type, libc::TMPFS_MAGIC, "RAM-backed test cache");
        assert!(u128::from(info.f_bavail) * info.f_bsize as u128 > 1024 * 1024 * 1024);
    }
    OwnedDirectory(Some(
        tempfile::Builder::new()
            .prefix("integration-execution-authority-")
            .tempdir_in(cache)
            .unwrap(),
    ))
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        // The test child owns its own group, including any accidental descendants.
        unsafe { libc::kill(-(self.0.id() as i32), libc::SIGKILL) };
        let _ = self.0.wait();
    }
}

fn execute(
    mut command: Command,
    output: &Path,
    timeout: u64,
    extra: Option<&Path>,
) -> (ExitStatus, Vec<u8>, Vec<u8>) {
    let stdout = output.with_extension("stdout");
    let stderr = output.with_extension("stderr");
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&stdout)
                .unwrap(),
        ))
        .stderr(Stdio::from(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&stderr)
                .unwrap(),
        ))
        .process_group(0);
    // Bound disk growth even if a broken child emits faster than the polling
    // loop. Only an async-signal-safe resource syscall runs before exec.
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: OUTPUT_LIMIT as libc::rlim_t,
                rlim_max: OUTPUT_LIMIT as libc::rlim_t,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    let mut child = Process(command.spawn().unwrap());
    let started = Instant::now();
    let status = loop {
        assert!(
            started.elapsed() < Duration::from_secs(timeout),
            "history child timeout"
        );
        assert!(
            fs::metadata(&stdout).unwrap().len() <= OUTPUT_LIMIT,
            "unbounded stdout"
        );
        assert!(
            fs::metadata(&stderr).unwrap().len() <= 65536,
            "unbounded stderr"
        );
        if let Some(extra) = extra {
            if let Ok(metadata) = fs::metadata(extra) {
                assert!(metadata.len() <= OUTPUT_LIMIT, "unbounded SDK result");
            }
        }
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        thread::sleep(Duration::from_millis(10));
    };
    // Kill/wait descendants before reading logs or allowing TempDir cleanup.
    drop(child);
    assert!(fs::metadata(&stdout).unwrap().len() <= OUTPUT_LIMIT);
    assert!(fs::metadata(&stderr).unwrap().len() <= 65536);
    (status, fs::read(stdout).unwrap(), fs::read(stderr).unwrap())
}

fn environment(command: &mut Command, root: &Path, temporary: &Path) {
    command
        .env_clear()
        .env("LANG", "C.UTF-8")
        .env("COVEN_MULTIPLEXER", "")
        // Stronger than the old default branch: EVERY native child has no tools,
        // Python, runner import path, provider credentials, or runtime on PATH.
        .env("PATH", root.join("no-programs"))
        .env("PYTHONPATH", root.join("no-python"))
        .env("TMPDIR", temporary);
}

fn sdk_child(test_name: &str) -> bool {
    let Some(workspace) = std::env::var_os(SDK_WORKSPACE) else {
        return false;
    };
    assert_eq!(
        std::env::var(SDK_PARENT).unwrap().parse::<u32>().unwrap(),
        unsafe { libc::getppid() } as u32,
        "SDK entry is only for an actual supervised child, not a parent-gate override"
    );
    assert_eq!(
        std::env::args().skip(1).collect::<Vec<_>>(),
        vec![
            "--exact".to_owned(),
            test_name.to_owned(),
            "--nocapture".to_owned()
        ]
    );
    let workspace = PathBuf::from(workspace);
    let destination = PathBuf::from(std::env::var_os(SDK_RESULT).unwrap());
    assert!(workspace.is_absolute() && destination.is_absolute());
    assert_eq!(
        destination.file_name().unwrap(),
        "sdk-result",
        "SDK workspace {workspace:?}"
    );
    // The result is a sibling of the installed tree. Historical descriptive
    // workspace names can contain multiple normal path components (notably
    // metadata-backup_path-../backup); their depth does not identify the root.
    let root = destination.parent().unwrap().join("tree");
    let selected = workspace.strip_prefix(&root).unwrap_or_else(|_| {
        panic!(
            "SDK workspace {workspace:?} is outside fixture root {root:?}; result {destination:?}"
        )
    });
    assert!(
        !selected.as_os_str().is_empty(),
        "SDK workspace must select a captured case under {root:?}"
    );
    relative(selected);
    let mut result = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .unwrap();
    match coven::execution::history(&workspace).and_then(|value| value.canonical()) {
        Ok(bytes) => {
            result.write_all(b"O").unwrap();
            result.write_all(&bytes).unwrap();
        }
        Err(error) => {
            result.write_all(b"E").unwrap();
            result.write_all(error.code().as_bytes()).unwrap();
        }
    }
    true
}

pub fn run(family: &str, test_name: &str) {
    if sdk_child(test_name) {
        return;
    }
    let (raw, provenance_raw, reference, provenance_reference, counts): (
        &[u8],
        &[u8],
        &str,
        &str,
        [usize; 3],
    ) = match family {
        "authority" => (
            include_bytes!("../retirement/fixtures/integration_execution_authority.json"),
            include_bytes!(
                "../retirement/fixtures/integration_execution_authority_provenance.json"
            ),
            "377a5389f70f5e236d82d7609bfbd10023d3fd4ffda5ba76721bebd78022bc8e",
            "e66d9301a6dedfbb5165195a1000ccf968b748e95036f8c9e5ec41e6df7aca1d",
            [36, 70, 14],
        ),
        "v2" => (
            include_bytes!("../retirement/fixtures/integration_execution_v2.json"),
            include_bytes!("../retirement/fixtures/integration_execution_v2_provenance.json"),
            "bc23b8aefd44c1c2526822978b2a07605f06c84071f1305b9f20140dabf5d106",
            "ea6975d2bedb865401d8033b28145037e14821568d1a686367c111e820334883",
            [56, 117, 2],
        ),
        _ => panic!("unknown captured matrix"),
    };
    assert_eq!(sha(raw), reference);
    assert_eq!(sha(provenance_raw), provenance_reference);
    let corpus: Corpus = serde_json::from_slice(raw).unwrap();
    let provenance: Provenance = serde_json::from_slice(provenance_raw).unwrap();
    assert_eq!(corpus.schema_version, 1);
    assert_eq!(provenance.schema_version, 1);
    assert_eq!(corpus.historical_commit, PIN);
    assert_eq!(provenance.historical_commit, PIN);
    assert_eq!(corpus.family, family);
    assert_eq!(provenance.corpus_sha256, reference);
    assert_eq!(provenance.repeats, 2);
    assert!(provenance.complete_capture_byte_equal);
    assert_eq!(
        provenance
            .source_sha256
            .keys()
            .filter(|path| path.starts_with("runner/") && path.ends_with(".py"))
            .count(),
        25
    );
    let expected_counts: BTreeMap<_, _> =
        ["parity", "corruption_refusals", "native_profile_refusals"]
            .into_iter()
            .zip(counts)
            .map(|(key, value)| (key.to_owned(), value))
            .collect();
    assert_eq!(corpus.counts, expected_counts);
    assert_eq!(provenance.counts, expected_counts);
    assert_eq!(corpus.cases.len(), counts.into_iter().sum::<usize>());
    assert_eq!(
        corpus.cases.iter().map(|case| &case.id).collect::<Vec<_>>(),
        provenance.case_ids.iter().collect::<Vec<_>>()
    );
    assert_eq!(
        provenance.case_ids.iter().collect::<BTreeSet<_>>().len(),
        corpus.cases.len()
    );
    let summary: serde_json::Value =
        serde_json::from_slice(&corpus.bytes(&corpus.original_summary_stdout)).unwrap();
    assert_eq!(
        summary["total"].as_u64().unwrap() as usize,
        corpus.cases.len()
    );
    for (category, expected) in &expected_counts {
        assert_eq!(summary[category].as_u64().unwrap() as usize, *expected);
    }
    // Verify EVERY independent byte recipe, including Python-only resource
    // reports and captured exceptions that native refusal must not emit.
    for key in corpus.blobs.keys() {
        corpus.bytes(key);
    }
    let run = disk_run();
    let mut actual_counts = BTreeMap::<String, usize>::new();
    for (index, case) in corpus.cases.iter().enumerate() {
        assert!(case.id.starts_with(&format!("{:03}:", index + 1)));
        assert_eq!(case.before, case.after);
        assert_eq!(case.effects["inode"], "same-runtime-object");
        assert_eq!(case.effects["mtime_ns"], "unchanged");
        assert_eq!(case.effects["absent_files"], "remain-absent");
        assert_eq!(case.historical_check["exit"], 0);
        assert_eq!(case.argv.len(), 4);
        assert_eq!(case.argv[0], "execution");
        assert_eq!(case.argv[1], "history");
        assert_eq!(
            case.argv[2]["root_relative"].as_str().unwrap(),
            case.workspace.to_str().unwrap()
        );
        assert_eq!(case.argv[3], "--json");
        assert!(corpus.bytes(&case.stdin).is_empty());
        assert!(case.environment.is_object());
        assert_eq!(case.environment["COVEN_MULTIPLEXER"], "");
        assert_eq!(case.environment["LANG"], "C.UTF-8");
        assert_eq!(case.environment["TMPDIR"]["fixture_parent_relative"], "");
        assert_eq!(
            case.environment["PATH"].get("root_relative").is_some(),
            case.no_python
        );
        assert_eq!(case.profile, case.category == "native_profile_refusals");
        assert_eq!(case.accepted && !case.profile, case.category == "parity");
        let directory = OwnedDirectory(Some(
            tempfile::Builder::new()
                .prefix("case-")
                .tempdir_in(run.path())
                .unwrap(),
        ));
        let root = directory.path().join("tree");
        corpus.install(&case.before, &root);
        relative(&case.workspace);
        let workspace = root.join(&case.workspace);
        let _held = case.hold_workspace_lock.then(|| {
            assert_eq!(case.workspace, Path::new("held-lock"));
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(workspace.join("state/.workspace.lock"))
                .unwrap();
            use std::os::fd::AsRawFd;
            assert_eq!(
                unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                0
            );
            file
        });
        let before = inventory(&root);
        let timeout = if family == "authority" { 60 } else { 15 };
        let sdk_result = directory.path().join("sdk-result");
        let mut sdk = Command::new(std::env::current_exe().unwrap());
        sdk.args(["--exact", test_name, "--nocapture"])
            .current_dir(case.cwd.resolve(&root));
        environment(&mut sdk, &root, directory.path());
        // env_clear above intentionally precedes setting the test-only entry.
        sdk.env(SDK_WORKSPACE, &workspace)
            .env(SDK_RESULT, &sdk_result)
            .env(SDK_PARENT, std::process::id().to_string());
        let (status, out, err) = execute(
            sdk,
            &directory.path().join("sdk"),
            timeout,
            Some(&sdk_result),
        );
        assert!(
            status.success(),
            "{} SDK child failed: {status:?}; captured workspace {:?}; materialized workspace {workspace:?}; tree {root:?}; result {sdk_result:?}\nstdout: {}\nstderr: {}",
            case.id,
            case.workspace,
            child_stream(&out),
            child_stream(&err)
        );
        assert!(fs::metadata(&sdk_result).unwrap().len() <= OUTPUT_LIMIT);
        let sdk = fs::read(sdk_result).unwrap();
        match case.sdk_contract.as_str() {
            "report" => {
                assert_eq!(
                    sdk.first(),
                    Some(&b'O'),
                    "{} SDK: {:?}",
                    case.id,
                    String::from_utf8_lossy(&sdk)
                );
                exact(
                    &sdk[1..],
                    corpus.bytes(case.python_report_canonical.as_ref().unwrap()),
                    &format!("{} SDK full report", case.id),
                );
            }
            "refusal" => {
                assert_eq!(
                    sdk.first(),
                    Some(&b'E'),
                    "{} SDK accepted refused authority",
                    case.id
                );
                if let Some(expected) = &case.native_error_contains {
                    assert!(
                        std::str::from_utf8(&sdk[1..]).unwrap().contains(expected),
                        "{} SDK diagnostic",
                        case.id
                    );
                }
            }
            contract => panic!("unknown SDK contract: {contract}"),
        }
        assert_eq!(
            inventory(&root),
            before,
            "{} SDK changed complete fixture tree",
            case.id
        );
        let mut cli = Command::new(env!("CARGO_BIN_EXE_coven"));
        cli.args(["execution", "history"])
            .arg(&workspace)
            .arg("--json")
            .current_dir(case.cwd.resolve(&root));
        environment(&mut cli, &root, directory.path());
        let (status, out, err) = execute(cli, &directory.path().join("cli"), timeout, None);
        match case.native_contract.as_str() {
            "full-lossless-canonical-report" => {
                assert!(status.success(), "{}: {:?} {:?}", case.id, out, err);
                assert!(err.is_empty(), "{} unexpected stderr: {:?}", case.id, err);
                assert!(
                    out.ends_with(b"\n"),
                    "{} missing complete delivery",
                    case.id
                );
                assert!(out.is_ascii(), "{} non-ASCII presentation", case.id);
                let actual = values::parse(&out, Profile::Authority)
                    .unwrap()
                    .canonical()
                    .unwrap();
                exact(
                    &actual,
                    corpus.bytes(case.python_report_canonical.as_ref().unwrap()),
                    &format!("{} CLI full typed report", case.id),
                );
                assert!(case.python_exception.is_none());
                assert!(!corpus.bytes(&case.python_stdout).is_empty());
                assert!(corpus.bytes(&case.python_stderr).is_empty());
            }
            "nonzero-empty-stdout-original-diagnostic" => {
                assert!(
                    status.code().is_some_and(|code| code != 0),
                    "{} native accepted refused control",
                    case.id
                );
                assert!(out.is_empty(), "{} success output on refusal", case.id);
                // Python exception prose and native fixed codes are deliberately
                // different. Preserve the original code constraints, while also
                // requiring a complete native error envelope, never a crash or
                // arbitrary/partial output masquerading as a refusal.
                let diagnostic = std::str::from_utf8(&err).unwrap();
                let code = diagnostic
                    .strip_prefix("[ERROR] ")
                    .and_then(|message| message.strip_suffix('\n'))
                    .expect("complete native refusal envelope");
                assert!(!code.is_empty());
                assert!(code.bytes().all(|byte| byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || byte == b'_'));
                if let Some(expected) = &case.native_error_contains {
                    assert!(
                        std::str::from_utf8(&err).unwrap().contains(expected),
                        "{}: {:?}",
                        case.id,
                        err
                    );
                }
            }
            contract => panic!("unknown CLI contract: {contract}"),
        }
        assert_eq!(
            inventory(&root),
            before,
            "{} CLI changed namespace/bytes/mode/inode/mtime/evidence",
            case.id
        );
        *actual_counts.entry(case.category.clone()).or_default() += 1;
    }
    assert_eq!(actual_counts, expected_counts);
    drop(run);
    println!(
        "native {family}: {} original cases; {actual_counts:?}; SDK + CLI; no Python/runtime PATH",
        corpus.cases.len()
    );
}
