//! Compiled directly with installed rustc, never linked to Coven or a provider.
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

fn main() {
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
    let jobs = fs::read_dir(cwd.join(".coven/jobs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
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
    let jobs = fs::read_dir(cwd.join(".coven/jobs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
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
    println!(
        "{{\n  \"status\": \"completed\",\n  \"session_id\": \"fixture-native-session\",\n  \"session_dir\": {},\n  \"model\": {},\n  \"summary_path\": {},\n  \"request_path\": {},\n  \"turn_dir\": null,\n  \"response_path\": null\n}}",
        quote(session.to_str().unwrap()),
        quote(model),
        quote(summary.to_str().unwrap()),
        quote(session.join("request.md").to_str().unwrap())
    );
    std::io::stdout().flush().unwrap();
    if mode == "djinn-nonzero" {
        std::process::exit(7);
    }
}

fn hold(root: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !root.join("stop").exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}
