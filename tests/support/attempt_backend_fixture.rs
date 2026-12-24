//! Standalone std-only protocol doubles. Never executes installed Ygg or agents.
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq)]
enum J {
    Null,
    Bool(bool),
    Num(i64),
    Str(String),
    Arr(Vec<J>),
    Obj(BTreeMap<String, J>),
}
static NULL: J = J::Null;
impl J {
    fn get(&self, key: &str) -> &J {
        match self {
            J::Obj(map) => map.get(key).unwrap_or(&NULL),
            _ => &NULL,
        }
    }
    fn text(&self) -> &str {
        if let J::Str(text) = self {
            text
        } else {
            panic!("expected string: {self:?}")
        }
    }
    fn set(&mut self, key: &str, value: J) {
        if let J::Obj(map) = self {
            map.insert(key.into(), value);
        } else {
            panic!("expected object")
        }
    }
    fn remove(&mut self, key: &str) {
        if let J::Obj(map) = self {
            map.remove(key);
        }
    }
}
fn s(text: impl Into<String>) -> J {
    J::Str(text.into())
}
fn obj(fields: Vec<(&str, J)>) -> J {
    J::Obj(
        fields
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    )
}
fn arr(items: &[&str]) -> J {
    J::Arr(items.iter().map(|item| s(*item)).collect())
}
fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch < ' ' => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}
fn json(value: &J) -> String {
    match value {
        J::Null => "null".into(),
        J::Bool(value) => value.to_string(),
        J::Num(value) => value.to_string(),
        J::Str(value) => quote(value),
        J::Arr(values) => format!(
            "[{}]",
            values.iter().map(json).collect::<Vec<_>>().join(",")
        ),
        J::Obj(values) => format!(
            "{{{}}}",
            values
                .iter()
                .map(|(key, value)| format!("{}:{}", quote(key), json(value)))
                .collect::<Vec<_>>()
                .join(",")
        ),
    }
}
struct Parser<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl Parser<'_> {
    fn ws(&mut self) {
        while self.bytes.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at += 1;
        }
    }
    fn eat(&mut self, byte: u8) {
        self.ws();
        assert_eq!(self.bytes[self.at], byte);
        self.at += 1;
    }
    fn string(&mut self) -> String {
        self.eat(b'"');
        let mut bytes = Vec::new();
        loop {
            let byte = self.bytes[self.at];
            self.at += 1;
            match byte {
                b'"' => break,
                b'\\' => {
                    let escaped = self.bytes[self.at];
                    self.at += 1;
                    match escaped {
                        b'"' | b'\\' | b'/' => bytes.push(escaped),
                        b'n' => bytes.push(b'\n'),
                        b'r' => bytes.push(b'\r'),
                        b't' => bytes.push(b'\t'),
                        b'b' => bytes.push(8),
                        b'f' => bytes.push(12),
                        b'u' => {
                            let code = u32::from_str_radix(
                                std::str::from_utf8(&self.bytes[self.at..self.at + 4]).unwrap(),
                                16,
                            )
                            .unwrap();
                            self.at += 4;
                            let mut utf8 = [0; 4];
                            bytes.extend_from_slice(
                                char::from_u32(code)
                                    .unwrap()
                                    .encode_utf8(&mut utf8)
                                    .as_bytes(),
                            );
                        }
                        _ => panic!("bad escape"),
                    }
                }
                byte => {
                    assert!(byte >= 32);
                    bytes.push(byte);
                }
            }
        }
        String::from_utf8(bytes).unwrap()
    }
    fn value(&mut self) -> J {
        self.ws();
        match self.bytes[self.at] {
            b'"' => s(self.string()),
            b'{' => {
                self.at += 1;
                let mut map = BTreeMap::new();
                self.ws();
                if self.bytes[self.at] != b'}' {
                    loop {
                        let key = self.string();
                        self.eat(b':');
                        assert!(map.insert(key, self.value()).is_none());
                        self.ws();
                        if self.bytes[self.at] != b',' {
                            break;
                        }
                        self.at += 1;
                    }
                }
                self.eat(b'}');
                J::Obj(map)
            }
            b'[' => {
                self.at += 1;
                let mut values = Vec::new();
                self.ws();
                if self.bytes[self.at] != b']' {
                    loop {
                        values.push(self.value());
                        self.ws();
                        if self.bytes[self.at] != b',' {
                            break;
                        }
                        self.at += 1;
                    }
                }
                self.eat(b']');
                J::Arr(values)
            }
            b't' => {
                assert!(self.bytes[self.at..].starts_with(b"true"));
                self.at += 4;
                J::Bool(true)
            }
            b'f' => {
                assert!(self.bytes[self.at..].starts_with(b"false"));
                self.at += 5;
                J::Bool(false)
            }
            b'n' => {
                assert!(self.bytes[self.at..].starts_with(b"null"));
                self.at += 4;
                J::Null
            }
            _ => {
                let start = self.at;
                while self
                    .bytes
                    .get(self.at)
                    .is_some_and(|byte| byte.is_ascii_digit() || *byte == b'-')
                {
                    self.at += 1;
                }
                J::Num(
                    std::str::from_utf8(&self.bytes[start..self.at])
                        .unwrap()
                        .parse()
                        .unwrap(),
                )
            }
        }
    }
}
fn parse(bytes: &[u8]) -> J {
    let mut parser = Parser { bytes, at: 0 };
    let value = parser.value();
    parser.ws();
    assert_eq!(parser.at, bytes.len());
    value
}
fn load(path: impl AsRef<Path>) -> J {
    parse(&fs::read(path).unwrap())
}
fn save(path: impl AsRef<Path>, value: &J) {
    fs::write(path, json(value)).unwrap();
}
fn root() -> PathBuf {
    let executable = std::env::current_exe().unwrap();
    let root = executable.parent().unwrap().parent().unwrap().to_path_buf();
    assert!(root.is_absolute() && root.join("fixture-owned").is_file());
    root
}
fn mode(root: &Path) -> String {
    fs::read_to_string(root.join("mode")).unwrap()
}
fn option(args: &[String], name: &str) -> String {
    let at = args.iter().position(|arg| arg == name).unwrap();
    args[at + 1].clone()
}
fn emit(value: &J) {
    println!("{}", json(value));
    std::io::stdout().flush().unwrap();
}
fn phase(state: &str) -> J {
    obj(vec![("state", s(state))])
}
fn phases(attachment: &str) -> J {
    obj(vec![
        ("git", phase("succeeded")),
        ("attachment", phase(attachment)),
        ("setup", phase("not_requested")),
        ("presentation", phase("not_attempted")),
    ])
}
fn envelope(operation: Option<&str>, disposition: &str) -> J {
    obj(vec![
        ("contract", s("ygg.worktree.v1")),
        ("version", J::Num(1)),
        ("request_id", s("cli")),
        ("operation_id", operation.map_or(J::Null, s)),
        ("attempt_id", J::Null),
        ("owner_epoch", J::Null),
        ("disposition", s(disposition)),
    ])
}
fn repository(root: &Path) -> J {
    obj(vec![
        (
            "repo_id",
            s(fs::read_to_string(root.join("repo-id")).unwrap()),
        ),
        ("source_dir", s(root.join("source").to_str().unwrap())),
        ("common_dir", s(root.join("source/.git").to_str().unwrap())),
    ])
}

struct Process {
    child: Child,
    done: bool,
}
impl Drop for Process {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.child.kill();
            let end = Instant::now() + Duration::from_secs(1);
            while Instant::now() < end {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            eprintln!("fixture Git child could not be reaped");
        }
    }
}
fn git(root: &Path, cwd: &Path, args: &[&str]) -> Vec<u8> {
    assert!(cwd.starts_with(root));
    let stdout = root.join("fixture-git.stdout");
    let stderr = root.join("fixture-git.stderr");
    let child = Command::new(fs::read_to_string(root.join("real-git")).unwrap())
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
        ])
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("HOME", root.join("home"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("PATH", root.join("bin"))
        .env("TMPDIR", root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(fs::File::create(&stdout).unwrap())
        .stderr(fs::File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    let mut process = Process { child, done: false };
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = process.child.try_wait().unwrap() {
            process.done = true;
            assert!(status.success(), "{}", fs::read_to_string(&stderr).unwrap());
            break;
        }
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(fs::read(&stderr).unwrap().is_empty());
    fs::read(stdout).unwrap()
}

fn ygg(root: &Path, args: &[String]) {
    let mut stdin = Vec::new();
    std::io::stdin().read_to_end(&mut stdin).unwrap();
    assert!(stdin.is_empty());
    let call = obj(vec![
        ("args", J::Arr(args.iter().map(s).collect())),
        ("stdin_bytes", J::Num(0)),
        ("pid", J::Num(std::process::id().into())),
    ]);
    let mut log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("ygg.calls.jsonl"))
        .unwrap();
    writeln!(log, "{}", json(&call)).unwrap();
    let selected = mode(root);
    if args == ["capabilities", "--json"] {
        if selected == "capabilities-overflow" {
            std::io::stdout().write_all(&vec![b'x'; 1048577]).unwrap();
            return;
        }
        let mut response = envelope(None, "succeeded");
        response.set(
            "capabilities",
            obj(vec![
                (
                    "actions",
                    arr(&[
                        "capabilities",
                        "list",
                        "open",
                        "create",
                        "remove",
                        "operation.inspect",
                        "operation.retry",
                        "operation.reconcile",
                    ]),
                ),
                (
                    "preview_actions",
                    arr(&["create", "remove", "operation.retry", "operation.reconcile"]),
                ),
                (
                    "apply_actions",
                    arr(if selected == "capabilities-missing" {
                        &["remove"]
                    } else {
                        &["create", "remove", "operation.retry", "operation.reconcile"]
                    }),
                ),
                ("presentation_adapters", arr(&[])),
                ("platforms", arr(&["linux", "darwin"])),
                ("checkpoint", s("reviewed_public_workflow")),
                (
                    "limits",
                    obj(vec![
                        ("read_budget_ms", J::Num(10000)),
                        ("mutation_budget_ms", J::Num(120000)),
                        ("request_bytes", J::Num(65536)),
                        ("response_bytes", J::Num(1048576)),
                    ]),
                ),
            ]),
        );
        emit(&response);
        return;
    }
    assert!(args.len() >= 5);
    assert_eq!(&args[..2], ["-C", root.join("source").to_str().unwrap()]);
    assert_eq!(args[2], "worktree");
    if args[3] == "create" && !args.iter().any(|arg| arg == "--apply") {
        assert_eq!(args.len(), 12);
        assert_eq!(std::env::current_dir().unwrap(), root.join("source"));
        assert_eq!(args[4], "--branch-mode=new");
        let base = args[5].strip_prefix("--base=").unwrap().to_owned();
        let branch = args[6].strip_prefix("--branch=").unwrap().to_owned();
        assert_eq!(args[7], "--path");
        assert_eq!(args[9], "--operation-id");
        assert_eq!(args[11], "--json");
        let operation = option(args, "--operation-id");
        let path = option(args, "--path");
        assert!(Path::new(&path).starts_with(root) && !Path::new(&path).exists());
        assert_eq!(base, fs::read_to_string(root.join("base")).unwrap());
        let plan = obj(vec![
            ("version", J::Num(1)),
            ("action", s("create")),
            ("operation_id", s(&operation)),
            ("original_intent_digest", s("a".repeat(64))),
            ("repo_id", repository(root).get("repo_id").clone()),
            ("source_dir", s(root.join("source").to_str().unwrap())),
            ("inventory_revision", s("b".repeat(64))),
            ("path", s(&path)),
            ("branch_mode", s("new")),
            ("branch", s(&branch)),
            ("base_commit", s(&base)),
            ("parent_path", s(root.to_str().unwrap())),
            (
                "parent_identity",
                s(fs::read_to_string(root.join("parent-identity")).unwrap()),
            ),
            (
                "warnings",
                arr(&[
                    "Configured private attachments are selected at apply; no sandbox or frozen file list.",
                ]),
            ),
            ("digest", s("c".repeat(64))),
            (
                "evidence",
                obj(vec![
                    ("version", J::Num(1)),
                    ("internal_digest", s("d".repeat(64))),
                    (
                        "create",
                        obj(vec![
                            ("branch_mode", s("new")),
                            ("branch", s(branch)),
                            ("base", s(base)),
                            ("path", s(path)),
                        ]),
                    ),
                ]),
            ),
        ]);
        let mut response = envelope(Some(&operation), "preview");
        response.set("repository", repository(root));
        response.set("plan", plan);
        response.set(
            "phases",
            obj(vec![
                ("git", phase("not_attempted")),
                ("attachment", phase("not_attempted")),
                ("setup", phase("not_requested")),
                ("presentation", phase("not_attempted")),
            ]),
        );
        if selected == "preview-bad-operation" {
            response.set("operation_id", s("99999999-9999-4999-8999-999999999999"));
        }
        if selected == "preview-malformed" {
            println!("not public JSON");
            return;
        }
        save(root.join("preview.response.json"), &response);
        emit(&response);
        return;
    }
    if args[3] == "create" {
        assert_eq!(args.len(), 10);
        assert_eq!(args.last().unwrap(), "--json");
        assert!(args.iter().any(|arg| arg == "--apply"));
        for forbidden in [
            "--base",
            "--branch",
            "--branch-mode",
            "--path",
            "--worktree-root",
        ] {
            assert!(!args.iter().any(|arg| arg == forbidden));
        }
        let operation = option(args, "--operation-id");
        let retained = PathBuf::from(option(args, "--plan-file"));
        assert!(retained.starts_with(root.join("data/coven/attempts")));
        let attempt = retained.parent().unwrap();
        assert_eq!(
            attempt.file_name().unwrap().to_str().unwrap(),
            format!("attempt-{operation}")
        );
        assert!(load(attempt.join("apply.intent.json")).get("may_have_started") == &J::Bool(true));
        for name in [
            "approved.plan.json",
            "ygg.plan.json",
            "prompt.txt",
            "running.json",
        ] {
            assert!(attempt.join(name).is_file());
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                fs::metadata(attempt.join(name)).unwrap().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(
            load(attempt.join("running.json")),
            load(attempt.join("result.json"))
        );
        assert_eq!(
            load(attempt.join("running.json"))
                .get("control")
                .get("contract"),
            &s("coven.attempt-control.v1")
        );
        let mut plan = load(&retained);
        if plan.get("plan") != &J::Null {
            plan = plan.get("plan").clone();
        }
        let preview = load(root.join("preview.response.json"));
        assert_eq!(plan, preview.get("plan").clone());
        assert_eq!(plan.get("operation_id").text(), operation);
        fs::write(root.join("apply.pid"), std::process::id().to_string()).unwrap();
        fs::write(root.join("apply.ready"), b"ready").unwrap();
        if selected == "apply-hang" {
            hold(root);
            return;
        }
        let path = PathBuf::from(plan.get("path").text());
        let branch = plan.get("branch").text().to_owned();
        let base = plan.get("base_commit").text().to_owned();
        let mut response = envelope(
            Some(&operation),
            if selected == "refused" {
                "refused"
            } else {
                "succeeded"
            },
        );
        response.set("repository", repository(root));
        if selected == "refused" {
            response.set(
                "error",
                obj(vec![
                    ("code", s("fixture_refused")),
                    ("message", s("No apply performed")),
                ]),
            );
            emit(&response);
            std::process::exit(1);
        }
        git(
            root,
            &root.join("source"),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &branch,
                path.to_str().unwrap(),
                &base,
            ],
        );
        if selected == "dirty-target" {
            fs::write(path.join("unexpected-untracked"), b"unclean after apply").unwrap();
        }
        if selected == "apply-hang-after-create" {
            hold(root);
            return;
        }
        if selected == "apply-malformed" {
            println!("not an apply receipt");
            return;
        }
        if selected == "apply-overflow" {
            std::io::stdout().write_all(&vec![b'x'; 1048577]).unwrap();
            return;
        }
        let attachment = if selected == "unconfigured" {
            "unconfigured"
        } else if selected == "attachment-failed" {
            "failed"
        } else if selected == "uncertain" {
            "unknown"
        } else {
            "succeeded"
        };
        let stage = phases(attachment);
        let internal_digest = plan.get("evidence").get("internal_digest").clone();
        plan.remove("evidence");
        plan.set("digest", internal_digest);
        let checkout = "22222222-2222-4222-8222-222222222222";
        let epoch = "33333333-3333-4333-8333-333333333333";
        let mut receipt = obj(vec![
            ("version", J::Num(1)),
            ("namespace_id", s("11111111-1111-4111-8111-111111111111")),
            ("repo_id", repository(root).get("repo_id").clone()),
            ("operation_id", s(&operation)),
            (
                "intent",
                obj(vec![
                    ("action", s("create")),
                    ("source_dir", s(root.join("source").to_str().unwrap())),
                    (
                        "data_root",
                        s(root.join("data/yggdrasil/repos").to_str().unwrap()),
                    ),
                    (
                        "state_root",
                        s(root.join("state/yggdrasil/worktrees").to_str().unwrap()),
                    ),
                    (
                        "params",
                        preview.get("plan").get("evidence").get("create").clone(),
                    ),
                ]),
            ),
            ("intent_digest", s("a".repeat(64))),
            ("plan", plan.clone()),
            ("revision", J::Num(3)),
            (
                "status",
                s(if selected == "uncertain" {
                    "uncertain"
                } else {
                    "complete"
                }),
            ),
            ("owner_epoch", s(epoch)),
            ("worker_epoch", s(epoch)),
            ("phases", stage.clone()),
            ("registry_id", s(checkout)),
            ("proposed_checkout_id", s(checkout)),
            ("checkout_id", s(checkout)),
            ("checkout_ref", s("fixture-current-checkout-ref")),
        ]);
        if attachment == "succeeded" {
            // Full public AttachmentConsent shape, generated only from owned
            // roots and fake identities; no private configuration is discovered.
            receipt.set(
                "attachment_consent",
                load(root.join("configured-consent.json")),
            );
            receipt.set(
                "attachment_effects",
                obj(vec![
                    ("changed", J::Bool(true)),
                    ("links_created", J::Num(1)),
                    ("release_healthy", J::Bool(true)),
                ]),
            );
        }
        // Keep the strict complete receipt before applying exactly one fault.
        // This prevents an unrelated invalid baseline from masking a regression.
        save(root.join("baseline.receipt.json"), &receipt);
        match selected.as_str() {
            "receipt-complete-pending-phase" => receipt.set("pending_phase", s("attachment")),
            "receipt-missing-worker-epoch" => receipt.remove("worker_epoch"),
            "receipt-invalid-worker-epoch" => {
                receipt.set("worker_epoch", s("not-a-canonical-worker-uuid"))
            }
            // Exact public Receipt tag from receipts.go, not "hosted_open".
            "receipt-hosted-open-evidence" => {
                receipt.set("hosted_open_evidence", obj(vec![("version", J::Num(1))]))
            }
            _ => {}
        }
        if selected == "historical" {
            response.set("historical", J::Bool(true));
        }
        if selected == "attachment-failed" || selected == "uncertain" {
            response.set(
                "disposition",
                s(if selected == "uncertain" {
                    "unknown"
                } else {
                    "partial"
                }),
            );
            response.set(
                "error",
                obj(vec![
                    ("code", s("fixture_incomplete")),
                    ("message", s("Retain checkout; do not retry automatically")),
                ]),
            );
        }
        response.set("owner_epoch", s(epoch));
        response.set("plan", plan);
        response.set("phases", stage);
        response.set("receipt", receipt);
        save(root.join("apply.response.json"), &response);
        emit(&response);
        return;
    }
    assert_eq!(args[3], "open");
    assert_eq!(args.len(), 7);
    assert_eq!(
        option(args, "--checkout-id"),
        "22222222-2222-4222-8222-222222222222"
    );
    assert_eq!(args.last().unwrap(), "--json");
    let public = load(root.join("preview.response.json"));
    let plan = public.get("plan");
    let target = PathBuf::from(plan.get("path").text());
    if selected == "target-pointer-source" {
        // Simulate an independent replacement of only this owned target's
        // pointer; the readonly open response itself cannot make it trustworthy.
        fs::write(
            target.join(".git"),
            format!("gitdir: {}\n", root.join("source/.git").display()),
        )
        .unwrap();
    }
    let mut repo = repository(root);
    if selected == "open-wrong-repo" {
        repo.set("repo_id", s("f".repeat(64)));
    }
    let checkout = obj(vec![
        (
            "checkout_id",
            s(if selected == "open-wrong-id" {
                "44444444-4444-4444-8444-444444444444"
            } else {
                "22222222-2222-4222-8222-222222222222"
            }),
        ),
        ("checkout_ref", s("fixture-current-checkout-ref")),
        (
            "path",
            s(if selected == "open-wrong-path" {
                root.join("unrelated").to_str().unwrap().to_owned()
            } else {
                target.to_str().unwrap().to_owned()
            }),
        ),
        (
            "branch",
            if selected == "open-wrong-branch" {
                s("wrong-branch")
            } else {
                plan.get("branch").clone()
            },
        ),
        (
            "head",
            if selected == "open-wrong-head" {
                s("0".repeat(40))
            } else {
                plan.get("base_commit").clone()
            },
        ),
        ("main", J::Bool(false)),
        ("bare", J::Bool(false)),
        ("detached", J::Bool(false)),
        ("prunable", J::Bool(false)),
        ("locked", J::Bool(false)),
        ("available", J::Bool(true)),
        (
            "attachment",
            s(if selected == "unconfigured" {
                "unconfigured"
            } else {
                "attached"
            }),
        ),
        ("host", s("unconfigured")),
    ]);
    let mut response = envelope(None, "succeeded");
    response.set("repository", repo);
    response.set("checkout", checkout);
    emit(&response);
}

fn hold(root: &Path) {
    let end = Instant::now() + Duration::from_secs(20);
    while !root.join("stop").exists() && !root.join("release").exists() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn string_context(key: &str) -> String {
    parse(std::env::var("COVEN_JOB_CONTEXT").unwrap().as_bytes())
        .get(key)
        .text()
        .to_owned()
}
fn sections<'a>(prompt: &'a [u8], names: &[&str]) -> Vec<&'a [u8]> {
    let first = format!("{} UTF8_BYTES ", names[0]);
    let mut at = prompt
        .windows(first.len())
        .position(|part| part == first.as_bytes())
        .unwrap();
    let mut out = Vec::new();
    for name in names {
        let end = at + prompt[at..].iter().position(|byte| *byte == b'\n').unwrap();
        let prefix = format!("{name} UTF8_BYTES ");
        let size: usize = std::str::from_utf8(&prompt[at..end])
            .unwrap()
            .strip_prefix(prefix.as_str())
            .unwrap()
            .parse()
            .unwrap();
        at = end + 1;
        out.push(&prompt[at..at + size]);
        at += size;
        assert_eq!(prompt[at], b'\n');
        at += 1;
    }
    out
}
fn agent(root: &Path, args: &[String]) {
    if mode(root) == "source-leaf" {
        assert_eq!(std::env::current_dir().unwrap(), root.join("source"));
        assert_eq!(args, ["run", "--standalone", "--format", "json"]);
        let job = root.join("data/coven/jobs").join(string_context("job_id"));
        let mut input = Vec::new();
        std::io::stdin().read_to_end(&mut input).unwrap();
        assert_eq!(input, fs::read(root.join("task.txt")).unwrap());
        assert_eq!(
            load(job.join("running.json")),
            load(job.join("result.json"))
        );
        fs::write(root.join("source-job.path"), job.to_str().unwrap()).unwrap();
        emit(&obj(vec![
            ("type", s("text")),
            (
                "part",
                obj(vec![
                    ("type", s("text")),
                    ("text", s("SAVED_ATTEMPT_CONTEXT\n")),
                ]),
            ),
        ]));
        return;
    }
    let public = load(root.join("preview.response.json"));
    let target = PathBuf::from(public.get("plan").get("path").text());
    assert_eq!(std::env::current_dir().unwrap(), target);
    let native = args.first().is_some_and(|arg| arg == "session");
    let job = if native {
        assert_eq!(args.len(), 5);
        assert_eq!(&args[..2], ["session", "run"]);
        assert_eq!(&args[3..], ["--fg", "--json"]);
        PathBuf::from(&args[2]).parent().unwrap().to_path_buf()
    } else {
        assert_eq!(args, ["run", "--standalone", "--format", "json"]);
        root.join("data/coven/jobs").join(string_context("job_id"))
    };
    let initial = load(job.join("running.json"));
    assert_eq!(initial, load(job.join("result.json")));
    let prompt = fs::read(job.join("prompt.txt")).unwrap();
    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input).unwrap();
    if native {
        assert!(input.is_empty());
        assert_eq!(prompt, fs::read(job.join("session/request.md")).unwrap());
    } else {
        assert_eq!(prompt, input);
    }
    let role = std::str::from_utf8(&prompt)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .strip_prefix("Managed role: ")
        .unwrap();
    assert!(["implementer", "reviewer"].contains(&role));
    let coordinator = root
        .join("data/coven/jobs")
        .join(initial.get("lineage").get("parent_job_id").text());
    assert_eq!(
        load(coordinator.join("running.json")),
        load(coordinator.join("result.json"))
    );
    fs::write(job.join("fixture.pid"), std::process::id().to_string()).unwrap();
    unsafe extern "C" {
        fn getppid() -> i32;
    }
    fs::write(job.join("owned-cli.pid"), unsafe { getppid() }.to_string()).unwrap();
    fs::write(root.join(format!("{role}.job")), job.to_str().unwrap()).unwrap();
    let report = if role == "implementer" {
        fs::write(target.join("tracked.txt"), b"ATTEMPT_SELECTED_CHANGE\n").unwrap();
        fs::write(target.join("new.txt"), b"ATTEMPT_UNTRACKED_CHANGE\n").unwrap();
        "Implementation claims: no changes made.\n"
    } else {
        let parts = sections(
            &prompt,
            &[
                "original_task",
                "implementation_report",
                "workspace_changes",
            ],
        );
        assert_eq!(parts[0], fs::read(coordinator.join("prompt.txt")).unwrap());
        assert_eq!(
            parts[1],
            fs::read(coordinator.join("implementation.report.txt")).unwrap()
        );
        assert_eq!(
            parts[2],
            fs::read(coordinator.join("review.changes.txt")).unwrap()
        );
        assert!(
            std::str::from_utf8(parts[2])
                .unwrap()
                .contains("ATTEMPT_SELECTED_CHANGE")
        );
        "Review findings:\n- HIGH: inert finding; not task acceptance.\n"
    };
    fs::write(root.join(format!("{role}.ready")), b"ready").unwrap();
    if mode(root) == "workflow-hold" {
        hold(root);
    }
    if native {
        fs::write(job.join("session/summary.md"), report).unwrap();
        fs::write(job.join("session/request.md"), b"").unwrap();
        emit(&obj(vec![
            ("status", s("completed")),
            ("session_id", s("fixture-session")),
            ("session_dir", s(job.join("session").to_str().unwrap())),
            ("model", s("fixture-model")),
            (
                "summary_path",
                s(job.join("session/summary.md").to_str().unwrap()),
            ),
            (
                "request_path",
                s(job.join("session/request.md").to_str().unwrap()),
            ),
            ("turn_dir", J::Null),
            ("response_path", J::Null),
        ]));
    } else {
        emit(&obj(vec![
            ("type", s("text")),
            ("part", obj(vec![("type", s("text")), ("text", s(report))])),
        ]));
    }
    if mode(root) == "workflow-fail" && role == "implementer" {
        std::process::exit(7);
    }
}
fn main() {
    let root = root();
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let executable = std::env::current_exe().unwrap();
    match executable.file_name().unwrap().to_str().unwrap() {
        "ygg" => ygg(&root, &args),
        "nvim" => save(
            root.join("editor.json"),
            &obj(vec![
                ("args", J::Arr(args.iter().map(s).collect())),
                ("cwd", s(std::env::current_dir().unwrap().to_str().unwrap())),
            ]),
        ),
        "djinn" | "opencode" => agent(&root, &args),
        _ => panic!("only private named protocol doubles are executable"),
    }
}
