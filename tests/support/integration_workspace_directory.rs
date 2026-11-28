//! Real Git isolation, full historical asset bytes, native CLI and inert transports.
use crate::commands_support as shared;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, File},
    os::unix::{
        ffi::OsStrExt,
        fs::{PermissionsExt, symlink},
    },
    path::{Component, Path, PathBuf},
    process::Command,
};

const RAW: &[u8] = include_bytes!("../retirement/fixtures/integration_workspace_directory.json");
const PROOF: &[u8] =
    include_bytes!("../retirement/fixtures/integration_workspace_directory_provenance.json");
const PROOF_SHA: &str = "d63940fec85be7a90fc36c3ebac540b7239575dbd9f7df5c6d5a1f54db30548a";
const TOKEN: &str = "__INTEGRATION_WORKSPACE_RUN__";

struct Evidence {
    source: Value,
    rows: Vec<Value>,
    blobs: BTreeMap<String, Vec<u8>>,
    trees: BTreeMap<String, Vec<Value>>,
}
impl Evidence {
    fn load() -> Self {
        assert_eq!(shared::sha(PROOF), PROOF_SHA);
        let proof: Value = serde_json::from_slice(PROOF).unwrap();
        assert_eq!(proof["corpus_sha256"].as_str().unwrap(), shared::sha(RAW));
        let source: Value = serde_json::from_slice(RAW).unwrap();
        assert_eq!(source["pin"], "a6ab8bfa27a069e21bb6126c1a40f453b5dae252");
        assert_eq!(source["schema"], 1);
        assert_eq!(source["kind"], "directory");
        assert_eq!(source["original_assertions"], 29);
        assert_eq!(source["original_control_flow_signatures"], 67);
        assert_eq!(source["source_sha256"], proof["source_sha256"]);
        assert_eq!(
            source["source_sha256"]
                .as_object()
                .unwrap()
                .keys()
                .filter(|k| k.starts_with("runner/") && k.ends_with(".py"))
                .count(),
            25
        );
        assert_eq!(source["rows"].as_array().unwrap().len(), 76);
        let rows = source["rows"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(i, envelope)| {
                let json = envelope["json"].as_str().unwrap();
                assert_eq!(shared::sha(json.as_bytes()), envelope["sha256"]);
                let row: Value = serde_json::from_str(json).unwrap();
                assert_eq!(row["id"], format!("directory-operation-{:03}", i + 1));
                assert_eq!(row["id"], envelope["id"]);
                row
            })
            .collect();
        let blobs: BTreeMap<_, _> = source["blobs"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, blob)| {
                let length = blob["length"].as_u64().unwrap() as usize;
                assert!(length < 8 * 1024 * 1024);
                let mut raw = Vec::new();
                for chunk in blob["chunks"].as_array().unwrap() {
                    let part = STANDARD.decode(chunk[0].as_str().unwrap()).unwrap();
                    let count = chunk[1].as_u64().unwrap();
                    assert!(count > 0 && part.len() <= 4096);
                    assert!(raw.len() + part.len() * count as usize <= length);
                    for _ in 0..count {
                        raw.extend_from_slice(&part);
                    }
                }
                assert_eq!(raw.len(), length);
                assert_eq!(&shared::sha(&raw), key);
                (key.clone(), raw)
            })
            .collect();
        let trees = source["trees"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, value)| {
                let raw = value.as_str().unwrap();
                assert_eq!(&shared::sha(raw.as_bytes()), key);
                let entries: Vec<Value> = serde_json::from_str(raw).unwrap();
                let mut paths = BTreeSet::new();
                for entry in &entries {
                    let path = entry["path"].as_str().unwrap();
                    assert!(
                        Path::new(path)
                            .components()
                            .all(|c| matches!(c, Component::Normal(_)))
                    );
                    assert!(paths.insert(path));
                    assert!(!Path::new(path).starts_with(".git"));
                    if let Some(blob) = entry.get("blob") {
                        assert!(blobs.contains_key(blob.as_str().unwrap()));
                    }
                }
                (key.clone(), entries)
            })
            .collect();
        Self {
            source,
            rows,
            blobs,
            trees,
        }
    }
    fn bind(&self, text: &str, run: &Path) -> String {
        text.replace(TOKEN, run.to_str().unwrap())
    }
    fn bytes(&self, key: &Value, run: &Path) -> Vec<u8> {
        shared::replace(
            &self.blobs[key.as_str().unwrap()],
            TOKEN.as_bytes(),
            run.as_os_str().as_bytes(),
        )
    }
    fn install(&self, key: &Value, control: &Path, run: &Path) {
        if control.exists() {
            for entry in fs::read_dir(control).unwrap() {
                let entry = entry.unwrap();
                if entry.file_name() == ".git" {
                    continue;
                }
                let path = entry.path();
                if path.is_dir() && !path.is_symlink() {
                    fs::remove_dir_all(path).unwrap();
                } else {
                    fs::remove_file(path).unwrap();
                }
            }
        } else {
            fs::create_dir_all(control).unwrap();
        }
        for entry in &self.trees[key.as_str().unwrap()] {
            let path = control.join(entry["path"].as_str().unwrap());
            match entry["kind"].as_str().unwrap() {
                "dir" => fs::create_dir_all(&path).unwrap(),
                "link" => symlink(self.bind(entry["target"].as_str().unwrap(), run), path).unwrap(),
                "file" => {
                    let mut raw = self.bytes(&entry["blob"], run);
                    if entry["path"] == "state/runtime-launch-control.json" {
                        let old: Value = serde_json::from_slice(&raw).unwrap();
                        if let Some(location) = old.get("location") {
                            use std::os::unix::fs::MetadataExt;
                            let metadata = fs::metadata(control).unwrap();
                            for (name, value) in
                                [("device", metadata.dev()), ("inode", metadata.ino())]
                            {
                                raw = shared::replace_once(
                                    &raw,
                                    format!("\"{name}\":{}", location[name]).as_bytes(),
                                    format!("\"{name}\":{value}").as_bytes(),
                                );
                            }
                        }
                    }
                    fs::write(path, raw).unwrap();
                }
                _ => panic!("unexpected fixture kind"),
            }
        }
        for entry in self.trees[key.as_str().unwrap()].iter().rev() {
            let path = control.join(entry["path"].as_str().unwrap());
            if entry["kind"] != "link" {
                fs::set_permissions(
                    &path,
                    fs::Permissions::from_mode(entry["mode"].as_u64().unwrap() as u32),
                )
                .unwrap();
            }
            let path = CString::new(path.as_os_str().as_bytes()).unwrap();
            let times = [libc::timespec {
                tv_sec: 1,
                tv_nsec: 0,
            }; 2];
            assert_eq!(
                unsafe {
                    libc::utimensat(
                        libc::AT_FDCWD,
                        path.as_ptr(),
                        times.as_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                },
                0
            );
        }
    }
    fn native(&self, binary: &Path, run: &Path, row: &Value) -> Command {
        let mut command = shared::command(binary, run, run);
        for arg in row["argv"].as_array().unwrap() {
            command.arg(self.bind(arg.as_str().unwrap(), run));
        }
        for (name, value) in row["env"].as_object().unwrap() {
            command.env(name, self.bind(value.as_str().unwrap(), run));
        }
        // Even unexpected backend calls can reach only the inert images.
        command.env(
            "PATH",
            format!(
                "{}:/usr/bin:/bin",
                run.join("isolation-fixture/backend-bin").display()
            ),
        );
        command.env(
            "ISOLATION_TRANSCRIPT",
            run.join("isolation-fixture/backend.jsonl"),
        );
        if row["env"].get("ISOLATION_MODE").is_none() {
            command.env("ISOLATION_MODE", "team");
        }
        if row["env"].get("ISOLATION_LABEL").is_none() {
            command.env("ISOLATION_LABEL", "coven-control-quoted-path");
        }
        command
    }
}

fn git(run: &Path, root: &Path, args: &[&str]) {
    assert!(root.starts_with(run));
    let mut command = Command::new("/usr/bin/git");
    command
        .args(["-c", "core.hooksPath=/dev/null", "-C"])
        .arg(root)
        .args(args)
        .current_dir(run)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00+00:00")
        .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00+00:00")
        .env("TMPDIR", run);
    let result = shared::Process::spawn(&mut command, run).finish();
    assert_eq!(result.code, 0, "Git fixture {args:?}: {:?}", result.err);
}

fn repositories(run: &Path, base: &Path, control: &Path) {
    git(run, control, &["init"]);
    let control_alias = base.join("control-index-alias");
    fs::create_dir(&control_alias).unwrap();
    symlink(control.join(".git"), control_alias.join(".git")).unwrap();
    let source = base.join("source one");
    fs::create_dir(&source).unwrap();
    git(run, &source, &["init"]);
    git(
        run,
        &source,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    );
    git(
        run,
        &source,
        &[
            "worktree",
            "add",
            "-b",
            "isolation-fixture",
            base.join("linked 'two").to_str().unwrap(),
        ],
    );
    for name in ["independent", "bare"] {
        let path = base.join(name);
        fs::create_dir(&path).unwrap();
        git(
            run,
            &path,
            if name == "bare" {
                &["init", "--bare"]
            } else {
                &["init"]
            },
        );
    }
    let shared_index = base.join("shared-index-alias");
    fs::create_dir(&shared_index).unwrap();
    symlink(source.join(".git"), shared_index.join(".git")).unwrap();
    fs::create_dir(source.join("subdir")).unwrap();
    symlink(source, base.join("alias")).unwrap();
}

fn bind_control(
    mut expected: Vec<u8>,
    actual: &[u8],
    location: &Value,
    control: &Path,
    bindings: &mut BTreeMap<String, String>,
) -> Vec<u8> {
    use std::os::unix::fs::MetadataExt;
    let value: Value = serde_json::from_slice(actual).unwrap();
    let reference: Value = serde_json::from_slice(&expected).unwrap();
    for field in ["workspace_id", "epoch_id"] {
        let id = value[field].as_str().unwrap();
        assert_eq!(id.len(), 32);
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_eq!(&id[12..13], "4");
        assert!(matches!(&id[16..17], "8" | "9" | "a" | "b"));
        let old = reference[field].as_str().unwrap();
        bindings.insert(old.into(), id.into());
        expected = shared::replace_once(
            &expected,
            format!("\"{field}\":\"{old}\"").as_bytes(),
            format!("\"{field}\":\"{id}\"").as_bytes(),
        );
    }
    let metadata = fs::metadata(control).unwrap();
    for (field, number) in [("device", metadata.dev()), ("inode", metadata.ino())] {
        assert_eq!(value["location"][field], number);
        assert_eq!(reference["location"][field], location[field]);
        expected = shared::replace_once(
            &expected,
            format!("\"{field}\":{}", location[field]).as_bytes(),
            format!("\"{field}\":{number}").as_bytes(),
        );
    }
    expected
}

fn git_unchanged(
    before: &BTreeMap<String, shared::Fact>,
    after: &BTreeMap<String, shared::Fact>,
) -> bool {
    before
        .iter()
        .filter(|(path, _)| Path::new(path).starts_with(".git"))
        .collect::<BTreeMap<_, _>>()
        == after
            .iter()
            .filter(|(path, _)| Path::new(path).starts_with(".git"))
            .collect::<BTreeMap<_, _>>()
}

fn safe_initial_manifest(raw: &[u8], control: &Path, run: &Path) -> Vec<u8> {
    // Same explicit quoted-root policy as the init corpus's safe_manifest:
    // transform only the captured unsafe printf prefix, never a native script.
    let manifest: toml::Value = std::str::from_utf8(raw).unwrap().parse().unwrap();
    assert_eq!(
        manifest["vars"]["COVEN_DIR"].as_str().unwrap(),
        control.to_str().unwrap()
    );
    let quote = |text: &str| format!("'{}'", text.replace('\'', "'\"'\"'"));
    let mut expected = raw.to_vec();
    let mut count = 0;
    for window in manifest["sessions"][0]["windows"].as_array().unwrap() {
        let Some(agent) = window["name"].as_str().unwrap().strip_prefix("agent-") else {
            continue;
        };
        let old = window["panes"][0]["command"].as_str().unwrap();
        let prefix = format!(
            "printf 'Agent: {agent}\\nPrompt: {}/prompts/{agent}.md\\n'",
            control.display()
        );
        let tail = old
            .strip_prefix(&prefix)
            .expect("captured initial printf prefix");
        assert!(tail.starts_with("; "));
        let script = format!(
            "printf '%s\\n' {} {}{tail}",
            quote(&format!("Agent: {agent}")),
            quote(&format!("Prompt: {}/prompts/{agent}.md", control.display()))
        );
        let mut syntax = Command::new("/bin/sh");
        syntax
            .args(["-n", "-c", &script])
            .current_dir(control)
            .env_clear()
            .env("PATH", "")
            .env("TMPDIR", run);
        let result = shared::Process::spawn(&mut syntax, run).finish();
        assert_eq!(result.code, 0);
        assert!(result.out.is_empty() && result.err.is_empty());
        expected = shared::replace_once(
            &expected,
            format!("command = {}", serde_json::to_string(old).unwrap()).as_bytes(),
            format!("command = {}", serde_json::to_string(&script).unwrap()).as_bytes(),
        );
        count += 1;
    }
    assert_eq!(count, 2, "complete initial agent roster");
    expected
}

fn check(evidence: &Evidence, row: &Value, binary: &Path, run: &Path, control: &Path) {
    evidence.install(&row["input"], control, run);
    let transcript = control.parent().unwrap().join("backend.jsonl");
    if row["transcript_before"].is_null() {
        fs::write(&transcript, b"").unwrap();
    } else {
        fs::write(&transcript, evidence.bytes(&row["transcript_before"], run)).unwrap();
    }
    let before = shared::files(control);
    let _held: Vec<_> = ["goal.md", "dashboard.md"]
        .iter()
        .filter_map(|p| File::open(control.join(p)).ok())
        .collect();
    let result = shared::Process::spawn(&mut evidence.native(binary, run, row), run).finish();
    let after = shared::files(control);
    assert!(
        git_unchanged(&before, &after),
        "Git control namespace or metadata changed"
    );
    assert_eq!(
        result.code == 0,
        row["code"] == 0,
        "{}: {:?}",
        row["id"],
        result.err
    );
    let entries: BTreeMap<_, _> = evidence.trees[row["output"].as_str().unwrap()]
        .iter()
        .map(|e| (e["path"].as_str().unwrap(), e))
        .collect();
    assert_eq!(
        after
            .keys()
            .filter(|k| !Path::new(k).starts_with(".git"))
            .map(String::as_str)
            .collect::<Vec<_>>(),
        entries.keys().copied().collect::<Vec<_>>()
    );
    let mut bindings = BTreeMap::new();
    let newly_enabled = row["argv"][0] == "action" && row["argv"][1] == "enable-runtime-launch";
    for (name, actual) in &after {
        let old = before.get(name);
        if Path::new(name).starts_with(".git") {
            continue;
        }
        let entry = entries[name.as_str()];
        assert_eq!(actual.kind, entry["kind"].as_str().unwrap());
        assert_eq!(
            actual.mode as u64,
            entry["mode"].as_u64().unwrap(),
            "{} mode {name}",
            row["id"]
        );
        assert_eq!(actual.links, entry["links"].as_u64().unwrap());
        let mut expected = match actual.kind.as_str() {
            "file" => evidence.bytes(&entry["blob"], run),
            "link" => evidence
                .bind(entry["target"].as_str().unwrap(), run)
                .into_bytes(),
            _ => Vec::new(),
        };
        if row["argv"][0] == "init" && name == "coven.json" {
            assert!(
                old.is_none(),
                "initialization clock requires a newly created configuration"
            );
            let reference: Value = serde_json::from_slice(&expected).unwrap();
            let generated: Value = serde_json::from_slice(&actual.data).unwrap();
            let old_created = reference["created_at"].as_str().unwrap();
            shared::metadata(&serde_json::json!({"ts": old_created}), "ts");
            let created =
                shared::metadata(&serde_json::json!({"ts": generated["created_at"]}), "ts");
            expected = shared::replace_once(
                &expected,
                format!(
                    "\"created_at\": {}",
                    serde_json::to_string(old_created).unwrap()
                )
                .as_bytes(),
                format!(
                    "\"created_at\": {}",
                    serde_json::to_string(&created).unwrap()
                )
                .as_bytes(),
            );
        }
        if row["argv"][0] == "init" && name == "tmux/coven.toml" {
            assert!(
                control.to_str().unwrap().contains('\''),
                "quoted-root init policy fixture"
            );
            expected = safe_initial_manifest(&expected, control, run);
        }
        if matches!(name.as_str(), "logs/events.jsonl" | "logs/messages.jsonl")
            && old.map(|f| &f.data) != Some(&actual.data)
        {
            let prefix = old.map(|f| f.data.as_slice()).unwrap_or_default();
            if let Some(old) = old {
                assert_eq!(old.inode, actual.inode);
            }
            assert!(actual.data.starts_with(prefix));
            assert!(expected.starts_with(prefix));
            let suffix = shared::log_bindings(
                &expected[prefix.len()..],
                &actual.data[prefix.len()..],
                0,
                &mut bindings,
            );
            expected.truncate(prefix.len());
            expected.extend_from_slice(&suffix);
        }
        if name == "state/runtime-launch-control.json" {
            if newly_enabled {
                expected = bind_control(
                    expected,
                    &actual.data,
                    &row["location"],
                    control,
                    &mut bindings,
                );
            } else {
                assert_eq!(Some(actual), old);
                continue;
            }
        }
        shared::assert_fixture_bytes(
            &format!("{} complete bytes {name}", row["id"]),
            &actual.data,
            &expected,
        );
        let transition = &row["transition"][name];
        assert_eq!(
            old.is_some_and(|f| f.inode == actual.inode),
            transition["inode_same"].as_bool().unwrap(),
            "{} inode {name}",
            row["id"]
        );
        assert_eq!(
            old.is_some_and(|f| f.mtime == actual.mtime),
            transition["mtime_same"].as_bool().unwrap(),
            "{} mtime {name}",
            row["id"]
        );
    }
    let mut stdout = shared::apply_bindings(evidence.bytes(&row["stdout"], run), &bindings);
    if row["argv"][0] == "stop" && row["env"]["COVEN_MULTIPLEXER"] == "tmux" {
        assert_eq!(row["argv"].as_array().unwrap().len(), 2);
        assert_eq!(row["env"]["ISOLATION_MODE"], "stop");
        let echoes = row["inherited_backend_stdout"].as_array().unwrap();
        assert_eq!(echoes.len(), 1);
        assert_eq!(echoes[0]["offset"], 0);
        let echo = echoes[0]["text"].as_str().unwrap().as_bytes();
        assert_eq!(echo, b"{}\n", "captured kill-session fixture echo");
        assert!(
            stdout.is_empty(),
            "captured tmux stop has no CLI-owned text"
        );
        // Unlike restart, tmux down forwards the kill-session body. Preserve
        // exactly its independently captured inherited FD bytes, not any JSON.
        stdout.extend_from_slice(echo);
        shared::assert_fixture_bytes(
            "tmux stop inherited stdout provenance",
            &stdout,
            &evidence.bytes(&row["reference_stdout"], run),
        );
    }
    if newly_enabled {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::metadata(control).unwrap();
        for (name, number) in [("device", metadata.dev()), ("inode", metadata.ino())] {
            stdout = shared::replace_once(
                &stdout,
                format!("\"{name}\": {}", row["location"][name]).as_bytes(),
                format!("\"{name}\": {number}").as_bytes(),
            );
        }
    }
    shared::assert_fixture_bytes(
        &format!("{} complete stdout", row["id"]),
        &result.out,
        &stdout,
    );
    if result.code == 0 {
        assert!(result.err.is_empty());
    } else {
        assert!(!result.err.is_empty() && !evidence.bytes(&row["stderr"], run).is_empty());
        for code in [
            "agent_working_directories_refresh_required",
            "runtime_launch_v1_agent_directories_unsupported",
        ] {
            if std::str::from_utf8(&evidence.bytes(&row["stderr"], run))
                .unwrap()
                .contains(code)
            {
                assert!(std::str::from_utf8(&result.err).unwrap().contains(code));
            }
        }
    }
    if row["transcript"].is_null() {
        assert!(
            fs::read(&transcript).unwrap().is_empty(),
            "unexpected backend invocation"
        );
    } else {
        let parse = |raw: &[u8]| -> Vec<Value> {
            raw.split(|b| *b == b'\n')
                .filter(|s| !s.is_empty())
                .map(|s| serde_json::from_slice(s).unwrap())
                .collect()
        };
        let calls = parse(&fs::read(&transcript).unwrap());
        assert_eq!(
            calls,
            parse(&evidence.bytes(&row["transcript"], run)),
            "{} complete argv/cwd/PATH transcript",
            row["id"]
        );
        if row["env"]["ISOLATION_MODE"] == "team" || row["env"]["ISOLATION_MODE"] == "individual" {
            let agent_calls: Vec<_> = calls
                .iter()
                .filter(|c| {
                    c["argv"][0] == "new-window"
                        || (c["argv"][0] == "tab" && c["argv"][1] == "create")
                })
                .collect();
            assert_eq!(
                agent_calls.len(),
                if row["env"]["ISOLATION_MODE"] == "team" {
                    2
                } else {
                    1
                }
            );
            for call in agent_calls {
                let args = call["argv"].as_array().unwrap();
                let agent = if args.iter().any(|s| s == "agent-implementer") {
                    "source one"
                } else {
                    "linked 'two"
                };
                let flag = if args[0] == "new-window" {
                    "-c"
                } else {
                    "--cwd"
                };
                let i = args.iter().position(|s| s == flag).unwrap();
                assert_eq!(
                    args[i + 1],
                    control.parent().unwrap().join(agent).to_str().unwrap()
                );
            }
            assert!(
                calls
                    .iter()
                    .any(|c| c["argv"].as_array().unwrap().iter().any(|v| v
                        .as_str()
                        .is_some_and(|s| s.contains("/prompts/implementer.start.txt"))))
            );
        }
    }
}

fn refused(mut command: Command, run: &Path, control: &Path, transcript: &Path) {
    let before = shared::files(control);
    let calls = fs::read(transcript).unwrap();
    let result = shared::Process::spawn(&mut command, run).finish();
    assert_eq!(result.code, 1);
    assert!(result.out.is_empty() && !result.err.is_empty());
    assert_eq!(shared::files(control), before);
    assert_eq!(fs::read(transcript).unwrap(), calls);
}

fn preflight(evidence: &Evidence, binary: &Path, run: &Path, control: &Path) {
    let pristine = &evidence.rows[49];
    assert_eq!(pristine["argv"][0], "refresh");
    // Restore the original valid refresh result before each independent window.
    evidence.install(&pristine["output"], control, run);
    let starter = control.join("prompts/reviewer.start.txt");
    let original = fs::read(&starter).unwrap();
    let transcript = control.parent().unwrap().join("backend.jsonl");
    fs::write(&transcript, b"").unwrap();
    for contents in [None, Some(b"stale relative-path instructions\n".as_slice())] {
        match contents {
            None => fs::remove_file(&starter).unwrap(),
            Some(raw) => fs::write(&starter, raw).unwrap(),
        }
        for name in ["state/.workspace.lock", "state/.runtime-transport.lock"] {
            match fs::remove_file(control.join(name)) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => panic!("{e}"),
            }
        }
        for backend in ["tmux", "herdr"] {
            for args in [
                vec!["up", control.to_str().unwrap()],
                vec!["restart", control.to_str().unwrap()],
                vec!["up", "--replace", control.to_str().unwrap()],
            ] {
                let mut command = shared::command(binary, run, run);
                command
                    .args(args)
                    .env("COVEN_MULTIPLEXER", backend)
                    .env(
                        "PATH",
                        format!(
                            "{}:/usr/bin:/bin",
                            control.parent().unwrap().join("backend-bin").display()
                        ),
                    )
                    .env("ISOLATION_MODE", "team")
                    .env("ISOLATION_TRANSCRIPT", &transcript)
                    .env("ISOLATION_LABEL", "unused");
                refused(command, run, control, &transcript);
            }
        }
        fs::write(&starter, &original).unwrap();
    }
    for backend in ["tmux", "herdr"] {
        let held = shared::flock(&control.join("state/.runtime-transport.lock"));
        let before = shared::files(control);
        let mut command = shared::command(binary, run, run);
        command
            .args(["restart", control.to_str().unwrap()])
            .env("COVEN_MULTIPLEXER", backend)
            .env(
                "PATH",
                format!(
                    "{}:/usr/bin:/bin",
                    control.parent().unwrap().join("backend-bin").display()
                ),
            )
            .env("ISOLATION_MODE", "team")
            .env("ISOLATION_TRANSCRIPT", &transcript)
            .env("ISOLATION_LABEL", "unused");
        let mut child = shared::Process::spawn(&mut command, run);
        shared::wait_open(&mut child, &control.join("state/.runtime-transport.lock"));
        assert!(child.pending());
        assert_eq!(
            shared::files(control),
            before,
            "admission waiter had effects"
        );
        fs::write(&starter, b"changed after preflight\n").unwrap();
        let changed = shared::files(control);
        drop(held);
        let result = child.finish();
        assert_eq!(result.code, 1);
        assert!(result.out.is_empty());
        assert!(
            std::str::from_utf8(&result.err)
                .unwrap()
                .contains("agent_working_directories_refresh_required")
        );
        assert_eq!(shared::files(control), changed);
        assert!(fs::read(&transcript).unwrap().is_empty());
        fs::write(&starter, &original).unwrap();
    }
}

fn staged(evidence: &Evidence, binary: &Path, run: &Path, control: &Path, cell: usize) {
    let transcript = control.parent().unwrap().join("backend.jsonl");
    for (offset, backend) in ["tmux", "herdr"].iter().enumerate() {
        fs::write(&transcript, b"").unwrap();
        let expected = &evidence.source["stages"][(cell - 1) * 2 + offset];
        assert_eq!(expected["backend"], *backend);
        let mut command = shared::command(binary, run, run);
        command
            .args(["agent", "restart", control.to_str().unwrap(), "implementer"])
            .env("COVEN_MULTIPLEXER", backend)
            .env(
                "PATH",
                format!(
                    "{}:/usr/bin:/bin",
                    control.parent().unwrap().join("backend-bin").display()
                ),
            )
            .env("ISOLATION_MODE", "individual")
            .env("ISOLATION_TRANSCRIPT", &transcript)
            .env("ISOLATION_LABEL", "coven-control-quoted-path");
        let result = shared::Process::spawn(&mut command, run).finish();
        assert_eq!(result.code, 0, "{:?}", result.err);
        let calls: Vec<Value> = fs::read(&transcript)
            .unwrap()
            .split(|b| *b == b'\n')
            .filter(|s| !s.is_empty())
            .map(|s| serde_json::from_slice(s).unwrap())
            .collect();
        let staged = expected["agents"]["implementer"].as_array().unwrap();
        let script = evidence.bind(staged[0].as_str().unwrap(), run);
        let cwd = evidence.bind(staged[1].as_str().unwrap(), run);
        assert!(
            script.contains(
                &control
                    .join("prompts/implementer.start.txt")
                    .to_str()
                    .unwrap()
                    .replace('\'', "'\"'\"'")
            )
        );
        assert_eq!(
            cwd,
            control
                .parent()
                .unwrap()
                .join("source one")
                .to_str()
                .unwrap()
        );
        let window = calls
            .iter()
            .find(|c| {
                c["argv"][0] == "new-window" || (c["argv"][0] == "tab" && c["argv"][1] == "create")
            })
            .unwrap();
        let args = window["argv"].as_array().unwrap();
        let flag = if *backend == "tmux" { "-c" } else { "--cwd" };
        let position = args.iter().position(|v| v == flag).unwrap();
        assert_eq!(args[position + 1], cwd);
        assert!(
            calls.iter().any(|c| {
                let argv = c["argv"].as_array().unwrap();
                (argv[0] == "new-window" || (argv[0] == "pane" && argv[1] == "run"))
                    && argv.last().unwrap() == &script
            }),
            "full historical staged script was not passed literally"
        );
    }
}

pub fn run(binary: &Path) {
    let evidence = Evidence::load();
    let temporary = shared::tempdir("integration-directory-native-");
    let run = temporary.path();
    fs::create_dir(run.join("home")).unwrap();
    let base = run.join("isolation-fixture");
    fs::create_dir(&base).unwrap();
    let bin = base.join("backend-bin");
    fs::create_dir(&bin).unwrap();
    let fixture = bin.join("isolation-backend-fixture");
    let mut compiler = Command::new("rustc");
    compiler
        .args(["--edition=2024", "-O"])
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/support/integration_lifecycle_isolation_backend.rs"),
        )
        .arg("-o")
        .arg(&fixture)
        .env("TMPDIR", run);
    let compiled = shared::Process::spawn(&mut compiler, run).finish();
    assert_eq!(compiled.code, 0, "{:?}", compiled.err);
    for backend in ["tmux", "herdr"] {
        fs::copy(&fixture, bin.join(backend)).unwrap();
    }
    let control = base.join("control 'quoted $path");
    check(&evidence, &evidence.rows[0], binary, run, &control);
    repositories(run, &base, &control);
    let before = shared::files(&control);
    let mut deleted_git = before.clone();
    deleted_git.retain(|path, _| !Path::new(path).starts_with(".git"));
    assert!(git_unchanged(&before, &before));
    assert!(
        !git_unchanged(&before, &deleted_git),
        "whole Git namespace deletion escaped the guard"
    );
    for (index, row) in evidence.rows.iter().enumerate().skip(1) {
        check(&evidence, row, binary, run, &control);
        if (1..=4).contains(&index) {
            let manifest = fs::read_to_string(control.join("tmux/coven.toml")).unwrap();
            let manifest: toml::Value = manifest.parse().unwrap();
            let windows = manifest["sessions"][0]["windows"].as_array().unwrap();
            assert!(
                windows[0]["panes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|p| p["dir"].as_str() == Some("${COVEN_DIR}"))
            );
            let reviewer = if index <= 2 {
                "linked 'two"
            } else {
                "independent"
            };
            assert_eq!(
                windows[1]["panes"][0]["dir"].as_str().unwrap(),
                base.join("source one").to_str().unwrap()
            );
            assert_eq!(
                windows[2]["panes"][0]["dir"].as_str().unwrap(),
                base.join(reviewer).to_str().unwrap()
            );
            assert_eq!(
                fs::read(control.join("prompts/implementer.md")).unwrap(),
                b"Custom role prompt. Do not overwrite.\n"
            );
            for agent in ["implementer", "reviewer"] {
                assert!(
                    fs::read_to_string(control.join(format!("prompts/{agent}.start.txt")))
                        .unwrap()
                        .contains("Execution repository:")
                );
            }
            staged(&evidence, binary, run, &control, index);
            // Public reviewed workflow supplies the same no-publication v1
            // refusal the historical direct capture API asserted in each cell.
            let enabled = shared::Process::spawn(
                shared::command(binary, run, run)
                    .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                    .args([
                        "action",
                        "enable-runtime-launch",
                        control.to_str().unwrap(),
                        "--json",
                    ]),
                run,
            )
            .finish();
            assert_eq!(enabled.code, 0);
            let before = shared::files(&control);
            let calls_before = fs::read(base.join("backend.jsonl")).unwrap();
            let result = shared::Process::spawn(
                shared::command(binary, run, run)
                    .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                    .args([
                        "action",
                        "prepare-runtime-launch",
                        control.to_str().unwrap(),
                        "--json",
                    ]),
                run,
            )
            .finish();
            assert_eq!(result.code, 1);
            assert!(result.out.is_empty());
            assert!(
                std::str::from_utf8(&result.err)
                    .unwrap()
                    .contains("runtime_launch_v1_agent_directories_unsupported")
            );
            assert_eq!(shared::files(&control), before);
            assert_eq!(fs::read(base.join("backend.jsonl")).unwrap(), calls_before);
        }
        if index == 49 {
            preflight(&evidence, binary, run, &control);
        }
        if index == 47 || index == 48 {
            assert!(
                String::from_utf8(evidence.bytes(&row["stderr"], run))
                    .unwrap()
                    .contains("agent_working_directories_refresh_required")
            );
        }
    }
    // Every complete pure asset result and staged backend script is independently
    // pinned, including duplicate preparations on both sides of the lock.
    assert_eq!(evidence.source["assets"].as_array().unwrap().len(), 14);
    assert_eq!(evidence.source["stages"].as_array().unwrap().len(), 24);
    for asset in evidence.source["assets"].as_array().unwrap() {
        let manifest = evidence.bytes(&asset["manifest"], run);
        std::str::from_utf8(&manifest)
            .unwrap()
            .parse::<toml::Value>()
            .unwrap();
        for blob in asset["starters"].as_object().unwrap().values() {
            assert!(
                std::str::from_utf8(&evidence.bytes(blob, run))
                    .unwrap()
                    .contains("Execution repository:")
            );
        }
    }
    println!(
        "isolation: 76 historical CLI operations, 4 mapping/format cells, 14 invalid mappings, 12 stale preflights, 2 live post-admission windows, 4 backend launch modes"
    );
}
