//! Compiled directly with installed rustc, never linked to Coven or a provider.
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

fn main() {
    if std::env::current_exe().unwrap().file_name().unwrap() == "nvim" {
        let log = PathBuf::from(std::env::var_os("COVEN_EDITOR_FIXTURE_LOG").unwrap());
        let args = std::env::args()
            .skip(1)
            .map(|arg| quote(&arg))
            .collect::<Vec<_>>()
            .join(",");
        fs::write(
            log,
            format!(
                "{{\"args\":[{args}],\"cwd\":{},\"executable\":{}}}",
                quote(std::env::current_dir().unwrap().to_str().unwrap()),
                quote(std::env::current_exe().unwrap().to_str().unwrap())
            ),
        )
        .unwrap();
        return;
    }
    let root = PathBuf::from(std::env::var_os("COVEN_JOB_FIXTURE").unwrap());
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("attempts"))
        .unwrap()
        .write_all(b"attempt\n")
        .unwrap();
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(
        cwd,
        fs::canonicalize(root.join("workspace ; $literal \"quoted\" \\tab\t")).unwrap()
    );
    let mode = fs::read_to_string(root.join("mode")).unwrap();
    if mode.starts_with("managed-") {
        managed(&root, &cwd, &mode);
        return;
    }
    if mode.starts_with("lineage-") {
        lineage(&root, &cwd, &mode);
        return;
    }
    if std::env::current_exe().unwrap().file_name().unwrap() == "djinn" {
        djinn(&root, &cwd, &mode);
        return;
    }
    assert_eq!(
        std::env::args().skip(1).collect::<Vec<_>>(),
        ["run", "--standalone", "--format", "json"]
    );
    if mode == "no-input" {
        // Select using static fixture data, not stdin or the prompt. A pipe
        // smaller than the prompt proves that not all prompt bytes were accepted.
        // Shrinking can fail with EBUSY if Coven has already filled a larger pipe;
        // try larger (but still insufficient) capacities before reporting the limit.
        unsafe extern "C" {
            fn fcntl(fd: i32, command: i32, ...) -> i32;
        }
        const F_SETPIPE_SZ: i32 = 1031;
        const F_GETPIPE_SZ: i32 = 1032;
        for capacity in [4096_i32, 8192, 16384, 32768] {
            if unsafe { fcntl(0, F_SETPIPE_SZ, capacity) } > 0 {
                break;
            }
        }
        let capacity = unsafe { fcntl(0, F_GETPIPE_SZ) };
        assert!(capacity > 0, "stdin must be a Linux pipe");
        fs::write(root.join("stdin-capacity"), capacity.to_string()).unwrap();
        fs::write(root.join("started"), std::process::id().to_string()).unwrap();
        answer();
        std::io::stdout().flush().unwrap();
        return;
    }
    let mut prompt = Vec::new();
    std::io::stdin().read_to_end(&mut prompt).unwrap();
    assert_eq!(
        prompt,
        fs::read(root.join("prompt -- literal.txt")).unwrap()
    );
    let jobs = fs::read_dir(store_root())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("job-")
        })
        .collect::<Vec<_>>();
    assert_eq!(jobs.len(), 1);
    let job = &jobs[0];
    let initial = fs::read(job.join("running.json")).unwrap();
    assert_eq!(initial, fs::read(job.join("result.json")).unwrap());
    assert!(String::from_utf8(initial).unwrap().contains("\"running\""));
    assert_eq!(fs::read(job.join("prompt.txt")).unwrap(), prompt);
    fs::write(root.join("started"), std::process::id().to_string()).unwrap();
    match mode.as_str() {
        "happy" => print!(
            "{}",
            concat!(
                "{\"type\":\"step_start\"}\n",
                "{\"type\":\"text\",\"sessionID\":\"fixture-session\",\"part\":{\"type\":\"text\",\"text\":\"hello\"}}\n",
                "{\"type\":\"text\",\"part\":{\"type\":\"text\",\"text\":\" world\"}}\n",
                "{\"type\":\"step_finish\"}\n",
                "{\"type\":\"step_start\"}\n",
                "{\"type\":\"text\",\"part\":{\"type\":\"text\",\"text\":\" again\"}}\n",
                "{\"type\":\"step_finish\"}\n"
            )
        ),
        "recover" => {
            println!("{}", r#"{"type":"retry","error":{"message":"transient"}}"#);
            println!(
                "{}",
                r#"{"type":"tool_use","part":{"state":{"status":"error","error":"recoverable"}}}"#
            );
            answer();
        }
        "nonzero" => {
            answer();
            std::io::stdout().flush().unwrap();
            std::process::exit(7);
        }
        "malformed" => println!("not json"),
        "noanswer" => println!("{}", r#"{"type":"step_finish"}"#),
        "toperror" => {
            answer();
            println!(
                "{}",
                r#"{"type":"error","sessionID":"","error":{"message":"terminal"}}"#
            );
        }
        "persist" => {
            fs::create_dir(job.join("result.pending")).unwrap();
            answer();
        }
        "overflow" => {
            // Both streams participate in the shared capture budget.
            std::io::stderr().write_all(&vec![b'e'; 768]).unwrap();
            std::io::stdout().write_all(&vec![b'x'; 8192]).unwrap();
            std::io::stdout().flush().unwrap();
            hold(&root);
        }
        "hold" => hold(&root),
        "human" | "controls" | "progress" => {
            if mode == "progress" {
                progress_wait(&root);
            }
            println!(
                "{{\"type\":\"text\",\"part\":{{\"type\":\"text\",\"text\":{}}}}}",
                quote(prose(&mode))
            );
        }
        _ => panic!("unknown inert fixture mode"),
    }
}

fn answer() {
    println!(
        "{}",
        r#"{"type":"text","part":{"type":"text","text":"recovered"}}"#
    );
}

fn store_root() -> PathBuf {
    let data = PathBuf::from(std::env::var_os("XDG_DATA_HOME").expect("case-owned XDG namespace"));
    assert!(data.is_absolute());
    assert!(data.starts_with(PathBuf::from(
        std::env::var_os("COVEN_JOB_FIXTURE").unwrap()
    )));
    data.join("coven/jobs")
}

fn quote(text: &str) -> String {
    let mut output = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            '\u{08}' => output.push_str("\\b"),
            '\u{0c}' => output.push_str("\\f"),
            character if character < ' ' => {
                output.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => output.push(character),
        }
    }
    output.push('"');
    output
}

fn prose(mode: &str) -> &'static str {
    if mode == "controls" {
        "first line\n\tsecond line\r\x1b[2J\x1b]52;c;clipboard\x07\x08\0\u{85}\u{202e}\u{2028}\u{2029}"
    } else {
        "first line\n\tsecond line\n"
    }
}

fn progress_wait(root: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !root.join("release").exists() && !root.join("stop").exists() {
        assert!(Instant::now() < deadline, "fixture release deadline");
        std::thread::sleep(Duration::from_millis(10));
    }
}

// Decode the JSON string escapes used by the owned fixture paths, without deps.
fn unquote(text: &str) -> String {
    let mut chars = text
        .strip_prefix('"')
        .unwrap()
        .strip_suffix('"')
        .unwrap()
        .chars();
    let mut output = String::new();
    while let Some(character) = chars.next() {
        if character != '\\' {
            assert!(character != '"' && character >= ' ');
            output.push(character);
            continue;
        }
        output.push(match chars.next().unwrap() {
            '"' => '"',
            '\\' => '\\',
            '/' => '/',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'b' => '\u{08}',
            'f' => '\u{0c}',
            'u' => {
                let code = (0..4).fold(0, |code, _| {
                    code * 16 + chars.next().unwrap().to_digit(16).unwrap()
                });
                char::from_u32(code).unwrap()
            }
            escape => panic!("invalid JSON string escape {escape}"),
        });
    }
    output
}

fn djinn(root: &std::path::Path, cwd: &std::path::Path, mode: &str) {
    use std::os::unix::fs::MetadataExt;

    let args = std::env::args().skip(1).collect::<Vec<_>>();
    assert_eq!(args.len(), 5);
    assert_eq!(&args[..2], ["session", "run"]);
    assert_eq!(&args[3..], ["--fg", "--json"]);
    let session = PathBuf::from(&args[2]);
    assert!(session.is_absolute());
    let jobs = fs::read_dir(store_root())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("job-")
        })
        .collect::<Vec<_>>();
    assert_eq!(jobs.len(), 1);
    let job = &jobs[0];
    assert_eq!(session, job.join("session"));
    let initial = fs::read(job.join("running.json")).unwrap();
    assert_eq!(initial, fs::read(job.join("result.json")).unwrap());
    assert!(String::from_utf8(initial).unwrap().contains("\"running\""));
    let prompt = fs::read(root.join("prompt -- literal.txt")).unwrap();
    assert_eq!(fs::read(job.join("prompt.txt")).unwrap(), prompt);
    assert_eq!(fs::read(session.join("request.md")).unwrap(), prompt);
    let mut files = fs::read_dir(&session)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    files.sort();
    assert_eq!(files, ["djinn.toml", "request.md"]);
    assert_eq!(fs::metadata(&session).unwrap().mode() & 0o777, 0o700);
    for file in [
        job.join("prompt.txt"),
        session.join("request.md"),
        session.join("djinn.toml"),
    ] {
        assert_eq!(fs::metadata(file).unwrap().mode() & 0o777, 0o600);
    }
    let config = fs::read_to_string(session.join("djinn.toml")).unwrap();
    let literal = config
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == "workspace").then_some(value.trim())
        })
        .expect("bootstrap workspace");
    // Mirror Djinn's JSON decode, trim, then workspace canonicalization, rather
    // than treating JSON/TOML decoding alone as proof of the directory binding.
    let decoded = unquote(literal);
    let interpreted = fs::canonicalize(decoded.trim()).unwrap();
    assert_eq!(interpreted, cwd);
    assert_eq!(literal, quote(&format!("{}/.", cwd.display())));
    assert_eq!(
        fs::read(interpreted.join("workspace-marker")).unwrap(),
        b"selected workspace"
    );
    let trimmed = PathBuf::from(cwd.to_str().unwrap().trim());
    assert_ne!(interpreted, fs::canonicalize(&trimmed).unwrap());
    let mut stdin = Vec::new();
    std::io::stdin().read_to_end(&mut stdin).unwrap();
    assert!(
        stdin.is_empty(),
        "native Djinn gets a request file, not prompt stdin"
    );
    fs::write(root.join("started"), std::process::id().to_string()).unwrap();
    if mode == "progress" {
        progress_wait(root);
    }
    let answer = if matches!(mode, "human" | "controls" | "progress") {
        prose(mode)
    } else {
        "native folder answer\n"
    };
    fs::write(session.join("summary.md"), answer).unwrap();
    fs::write(session.join("request.md"), b"").unwrap();
    assert_eq!(
        fs::read(trimmed.join("workspace-marker")).unwrap(),
        b"different trimmed sibling"
    );
    assert_eq!(
        fs::read_dir(&trimmed).unwrap().count(),
        1,
        "trimmed sibling must remain untouched"
    );
    if mode == "djinn-malformed" {
        println!("not native JSON");
        return;
    }
    let summary = if mode == "djinn-outside" {
        root.join("outside-summary.md")
    } else {
        session.join("summary.md")
    };
    let model = if mode == "controls" {
        "fixture-model\r\x1b]0;title\x07\u{202e}\nmodel"
    } else {
        "fixture-model"
    };
    native_result(&session, &summary, model);
    if mode == "djinn-nonzero" {
        std::process::exit(7);
    }
}

fn native_result(session: &std::path::Path, summary: &std::path::Path, model: &str) {
    println!(
        "{{\n  \"status\": \"completed\",\n  \"session_id\": \"fixture-native-session\",\n  \"session_dir\": {},\n  \"model\": {},\n  \"summary_path\": {},\n  \"request_path\": {},\n  \"turn_dir\": null,\n  \"response_path\": null\n}}",
        quote(session.to_str().unwrap()),
        quote(model),
        quote(summary.to_str().unwrap()),
        quote(session.join("request.md").to_str().unwrap())
    );
    std::io::stdout().flush().unwrap();
}

struct Nested {
    child: std::process::Child,
    root: PathBuf,
    stdout: PathBuf,
    stderr: PathBuf,
    finished: bool,
    deadline: Instant,
}

impl Nested {
    fn start(
        root: &std::path::Path,
        workspace: &std::path::Path,
        job: &std::path::Path,
        stage: &str,
    ) -> Self {
        use std::process::{Command, Stdio};
        assert!(
            !root.join("stop").exists(),
            "fixture stopped before nested spawn"
        );
        let prompt = job.join(format!("child-{stage}.md"));
        fs::write(&prompt, format!("inert stage {stage}\n")).unwrap();
        let stdout = job.join(format!("nested-{stage}.stdout"));
        let stderr = job.join(format!("nested-{stage}.stderr"));
        // PATH contains only fixture agents and the explicitly linked built CLI.
        let child = Command::new("coven")
            .args(["job", "run"])
            .arg(workspace)
            .arg("--prompt-file")
            .arg(prompt)
            .args([
                "--json",
                "--timeout-seconds",
                "10",
                "--max-output-bytes",
                "65536",
            ])
            .env("COVEN_JOB_FIXTURE_STAGE", stage)
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout).unwrap())
            .stderr(fs::File::create(&stderr).unwrap())
            .spawn()
            .unwrap();
        let owned = Self {
            child,
            root: root.into(),
            stdout,
            stderr,
            finished: false,
            deadline: Instant::now() + Duration::from_secs(20),
        };
        fs::write(
            job.join(format!("nested-{stage}.pid")),
            owned.child.id().to_string(),
        )
        .unwrap();
        owned
    }

    fn finish(&mut self, deadline: Instant) -> i32 {
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                self.finished = true;
                for path in [&self.stdout, &self.stderr] {
                    assert!(fs::metadata(path).unwrap().len() <= 256 * 1024);
                }
                assert!(fs::read(&self.stderr).unwrap().is_empty());
                return status.code().unwrap();
            }
            assert!(!self.root.join("stop").exists(), "fixture stopped");
            assert!(
                Instant::now() < deadline.min(self.deadline),
                "nested CLI deadline"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Nested {
    fn drop(&mut self) {
        if !self.finished {
            let _ = fs::write(self.root.join("stop"), b"stop");
            // Cooperating nested fixtures observe stop and let their Coven CLI
            // reap them before we fall back to killing our direct CLI child.
            let deadline = Instant::now() + Duration::from_secs(6);
            while Instant::now() < deadline {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn lineage(root: &std::path::Path, cwd: &std::path::Path, mode: &str) {
    let deadline = Instant::now() + Duration::from_secs(25);
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    assert_eq!(args.len(), 5);
    assert_eq!(&args[..2], ["session", "run"]);
    assert_eq!(&args[3..], ["--fg", "--json"]);
    let session = PathBuf::from(&args[2]);
    let job = session.parent().unwrap();
    assert_eq!(job.parent().unwrap(), store_root());
    let stage = std::env::var("COVEN_JOB_FIXTURE_STAGE").unwrap_or_else(|_| "root".into());
    assert!(
        !root.join("stop").exists(),
        "fixture stopped before native run"
    );
    assert!(["root", "a", "b", "child", "grandchild"].contains(&stage.as_str()));
    let initial = fs::read(job.join("running.json")).unwrap();
    assert_eq!(initial, fs::read(job.join("result.json")).unwrap());
    assert!(String::from_utf8_lossy(&initial).contains("\"running\""));
    let prompt = fs::read(job.join("prompt.txt")).unwrap();
    assert_eq!(fs::read(session.join("request.md")).unwrap(), prompt);
    let mut stdin = Vec::new();
    std::io::stdin().read_to_end(&mut stdin).unwrap();
    assert!(stdin.is_empty());
    let context = std::env::var("COVEN_JOB_CONTEXT").expect("fresh UTF-8 context");
    assert!(
        context.len() <= 4096
            && context.contains(&quote(job.file_name().unwrap().to_str().unwrap()))
    );
    fs::write(job.join("fixture-context.json"), &context).unwrap();
    let unrelated = std::env::var("COVEN_JOB_FIXTURE_UNRELATED").unwrap();
    assert_eq!(unrelated, "retained unrelated value");
    fs::write(job.join("fixture-unrelated.txt"), &unrelated).unwrap();
    fs::write(job.join("fixture.pid"), std::process::id().to_string()).unwrap();
    fs::write(
        root.join(format!("stage-{stage}.job")),
        job.to_str().unwrap(),
    )
    .unwrap();
    if stage == "root" && matches!(mode, "lineage-mixed" | "lineage-concurrent") {
        let mut left = Nested::start(root, cwd, job, "a");
        if mode == "lineage-concurrent" {
            let mut right = Nested::start(root, cwd, job, "b");
            while !root.join("stage-a.job").exists() || !root.join("stage-b.job").exists() {
                assert!(Instant::now() < deadline && !root.join("stop").exists());
                std::thread::sleep(Duration::from_millis(10));
            }
            fs::write(root.join("concurrent-release"), b"release").unwrap();
            assert_eq!(left.finish(deadline), 0);
            assert_eq!(right.finish(deadline), 0);
        } else {
            assert_eq!(left.finish(deadline), 0);
            let mut right = Nested::start(root, cwd, job, "b");
            assert_eq!(right.finish(deadline), 1);
        }
    } else if (stage == "root"
        && matches!(
            mode,
            "lineage-chain" | "lineage-parent-fail" | "lineage-single"
        ))
        || (stage == "child" && mode == "lineage-chain")
    {
        let next = if stage == "root" {
            "child"
        } else {
            "grandchild"
        };
        let mut child = Nested::start(root, cwd, job, next);
        assert_eq!(child.finish(deadline), 0);
    } else if mode == "lineage-concurrent" && matches!(stage.as_str(), "a" | "b") {
        while !root.join("concurrent-release").exists() {
            assert!(Instant::now() < deadline && !root.join("stop").exists());
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    // Nested Command environments replace their context without changing ours,
    // and registration never edits the immutable parent's initial record.
    assert_eq!(std::env::var("COVEN_JOB_CONTEXT").unwrap(), context);
    assert_eq!(
        std::env::var("COVEN_JOB_FIXTURE_UNRELATED").unwrap(),
        unrelated
    );
    assert_eq!(fs::read(job.join("running.json")).unwrap(), initial);
    let answer = format!("lineage answer {stage}\n");
    fs::write(session.join("summary.md"), &answer).unwrap();
    fs::write(session.join("request.md"), b"").unwrap();
    native_result(&session, &session.join("summary.md"), "fixture-model");
    if (mode == "lineage-mixed" && stage == "b")
        || (mode == "lineage-parent-fail" && stage == "root")
    {
        std::process::exit(7);
    }
}

fn hold(root: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !root.join("stop").exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

// Read one string from our application's generated JSON, not arbitrary provider
// output. Full structural/context assertions remain in the integration driver.
fn string_field(json: &str, key: &str) -> String {
    let prefix = format!("\"{key}\":");
    let value = json.split_once(prefix.as_str()).unwrap().1.trim_start();
    assert!(value.starts_with('"'));
    let mut escaped = false;
    for (index, character) in value.char_indices().skip(1) {
        if escaped {
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == '"' {
            return unquote(&value[..=index]);
        }
    }
    panic!("unterminated generated JSON string");
}

fn managed(root: &std::path::Path, cwd: &std::path::Path, mode: &str) {
    use std::os::unix::fs::MetadataExt;
    unsafe extern "C" {
        fn getppid() -> i32;
        fn signal(number: i32, handler: usize) -> usize;
    }
    if mode == "managed-timeout" {
        // A leaf's floored deadline expires first. Ignore its TERM so its own
        // bounded cleanup crosses the coordinator's original three-second limit.
        assert_ne!(unsafe { signal(15, 1) }, usize::MAX);
    }
    let context = std::env::var("COVEN_JOB_CONTEXT").unwrap();
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let native = args.first().is_some_and(|arg| arg == "session");
    let job = if native {
        assert_eq!(args.len(), 5);
        assert_eq!(&args[..2], ["session", "run"]);
        assert_eq!(&args[3..], ["--fg", "--json"]);
        PathBuf::from(&args[2]).parent().unwrap().to_path_buf()
    } else {
        assert_eq!(args, ["run", "--standalone", "--format", "json"]);
        store_root().join(string_field(&context, "job_id"))
    };
    assert_eq!(job.parent().unwrap(), store_root());
    let initial = fs::read(job.join("running.json")).unwrap();
    assert_eq!(initial, fs::read(job.join("result.json")).unwrap());
    let initial_text = std::str::from_utf8(&initial).unwrap();
    assert_eq!(
        string_field(initial_text, "workspace"),
        cwd.to_str().unwrap()
    );
    let coordinator = store_root().join(string_field(initial_text, "parent_job_id"));
    let root_initial = fs::read(coordinator.join("running.json")).unwrap();
    assert_eq!(
        root_initial,
        fs::read(coordinator.join("result.json")).unwrap()
    );
    assert_eq!(
        string_field(std::str::from_utf8(&root_initial).unwrap(), "record_kind"),
        "managed_run"
    );
    let saved_prompt = fs::read(job.join("prompt.txt")).unwrap();
    let mut stdin = Vec::new();
    std::io::stdin().read_to_end(&mut stdin).unwrap();
    if native {
        assert!(stdin.is_empty());
        assert_eq!(
            fs::read(job.join("session/request.md")).unwrap(),
            saved_prompt
        );
    } else {
        assert_eq!(stdin, saved_prompt);
    }
    let prompt = std::str::from_utf8(&saved_prompt).unwrap();
    let role = prompt
        .lines()
        .next()
        .unwrap()
        .strip_prefix("Managed role: ")
        .unwrap();
    assert!(["contributor_a", "contributor_b", "synthesis"].contains(&role));
    assert_eq!(
        fs::read(coordinator.join(format!("{role}.prompt.txt"))).unwrap(),
        saved_prompt
    );
    for path in [coordinator.clone(), job.clone()] {
        assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o700);
    }
    for path in [
        coordinator.join("prompt.txt"),
        coordinator.join("running.json"),
        coordinator.join(format!("{role}.prompt.txt")),
        job.join("prompt.txt"),
        job.join("running.json"),
    ] {
        assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o600);
    }
    let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
    if let Some(expected) = std::env::var_os("COVEN_MANAGED_EXPECT_EXE") {
        if executable != PathBuf::from(expected).canonicalize().unwrap() {
            fs::write(root.join("shadow-backend-started"), b"wrong PATH candidate").unwrap();
            panic!("workspace shadow backend selected");
        }
    }
    fs::write(job.join("fixture-context.json"), &context).unwrap();
    let unrelated = std::env::var("COVEN_JOB_FIXTURE_UNRELATED").unwrap();
    assert_eq!(unrelated, "retained unrelated value");
    fs::write(job.join("fixture-unrelated.txt"), unrelated).unwrap();
    fs::write(job.join("fixture.pid"), std::process::id().to_string()).unwrap();
    fs::write(job.join("owned-cli.pid"), unsafe { getppid() }.to_string()).unwrap();
    fs::write(
        root.join(format!("managed-{role}.job")),
        job.to_str().unwrap(),
    )
    .unwrap();
    fs::write(
        root.join(format!("managed-{role}.exe")),
        executable.to_str().unwrap(),
    )
    .unwrap();
    fs::write(root.join(format!("managed-{role}.ready")), b"ready").unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    if role != "synthesis" {
        // Neither contributor can finish until both have actually launched.
        while !root.join("managed-contributor_a.ready").exists()
            || !root.join("managed-contributor_b.ready").exists()
        {
            assert!(
                Instant::now() < deadline && !root.join("stop").exists(),
                "contributor overlap barrier"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        if mode == "managed-budget" {
            // Cross a whole-second boundary once, so the driver can prove the
            // synthesis receives a smaller remainder instead of a renewed budget.
            std::thread::sleep(Duration::from_millis(1100));
        }
        if matches!(mode, "managed-hold" | "managed-timeout") {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !root.join("release").exists() && !root.join("stop").exists() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        if mode == "managed-contributor-fail" && role == "contributor_b" {
            // The failed A is not permission for the coordinator to cancel B.
            while !root.join("managed-contributor_a.finished").exists() {
                assert!(Instant::now() < deadline && !root.join("stop").exists());
                std::thread::sleep(Duration::from_millis(10));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    } else {
        for contributor in ["contributor_a", "contributor_b"] {
            assert!(
                root.join(format!("managed-{contributor}.finished"))
                    .exists()
            );
            let captured =
                fs::read(coordinator.join(format!("{contributor}.stdout.json"))).unwrap();
            assert!(captured.starts_with(b"{") && captured.len() <= 1024 * 1024);
            assert!(
                fs::read(coordinator.join(format!("{contributor}.stderr.log")))
                    .unwrap()
                    .is_empty()
            );
            for extension in ["stdout.json", "stderr.log"] {
                assert_eq!(
                    fs::metadata(coordinator.join(format!("{contributor}.{extension}")))
                        .unwrap()
                        .mode()
                        & 0o777,
                    0o600
                );
            }
        }
    }
    let over = (mode == "managed-contribution-over" && role == "contributor_a")
        || (mode == "managed-synthesis-over" && role == "synthesis");
    let answer = if over {
        "x".repeat(24577)
    } else if mode == "managed-budget" && role != "synthesis" {
        if role == "contributor_a" {
            "\u{e9}".repeat(12288)
        } else {
            "b".repeat(24576)
        }
    } else {
        format!("inert {role} answer\nsecond line\n")
    };
    fs::write(job.join("fixture-answer.raw"), &answer).unwrap();
    if mode == "managed-initial-tamper" && role == "contributor_a" {
        let mut changed = initial_text.to_owned();
        let start = changed.find("\"sha256\": \"").unwrap() + "\"sha256\": \"".len();
        assert!(
            changed[start..start + 64]
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        );
        changed.replace_range(start..start + 64, &"0".repeat(64));
        fs::write(job.join("running.json"), changed).unwrap();
    }
    if mode == "managed-persist" && role == "synthesis" {
        fs::create_dir(coordinator.join("result.pending")).unwrap();
    }
    fs::write(root.join(format!("managed-{role}.finished")), b"finished").unwrap();
    if mode == "managed-malformed" && role == "contributor_a" {
        println!("not the native agent protocol");
        return;
    }
    if native {
        fs::write(job.join("session/summary.md"), &answer).unwrap();
        fs::write(job.join("session/request.md"), b"").unwrap();
        native_result(
            &job.join("session"),
            &job.join("session/summary.md"),
            "fixture-model",
        );
    } else {
        println!(
            "{{\"type\":\"text\",\"part\":{{\"type\":\"text\",\"text\":{}}}}}",
            quote(&answer)
        );
        std::io::stdout().flush().unwrap();
    }
    if (mode == "managed-contributor-fail" && role == "contributor_a")
        || (mode == "managed-synthesis-fail" && role == "synthesis")
    {
        std::process::exit(7);
    }
}
