//! Human output only. Stored records and retained answer bytes are not rewritten.
use super::{Progress, RunReport};
use serde_json::Value;
use std::fs::File;
use std::io::{self, Write};

const DISPLAY_LIMIT: usize = 2 * 1024 * 1024;
const INLINE_LIMIT: usize = 4096;
const PROGRESS_LIMIT: usize = 4096; // Linux PIPE_BUF, including the terminal LF.

fn escaped(text: &str, multiline: bool, limit: usize) -> (String, bool) {
    let mut output = String::new();
    for character in text.chars() {
        if crate::unicode::printable(character) || (multiline && matches!(character, '\n' | '\t')) {
            if output.len() + character.len_utf8() > limit {
                return (output, true);
            }
            output.push(character);
        } else {
            let escape = character.escape_default().to_string();
            if output.len() + escape.len() > limit {
                return (output, true);
            }
            output.push_str(&escape);
        }
    }
    (output, false)
}

fn inline(text: &str, limit: usize) -> String {
    let (mut text, truncated) = escaped(text, false, limit.saturating_sub(5));
    if truncated {
        text.push_str("[...]");
    }
    text
}

fn label(value: &Value) -> String {
    inline(value.as_str().unwrap_or("not recorded"), INLINE_LIMIT)
}

/// Render a bounded terminal-safe view without a final LF. JSON is deliberately
/// not used to escape assistant prose: printable Unicode, LF and TAB are kept.
pub fn render_human(report: &RunReport) -> String {
    let record = &report.summary;
    let agent = label(&record["agent"]);
    let workspace = label(&record["workspace"]);
    if record["status"].as_str() == Some("preflight") {
        return format!(
            "Dry run: {agent}\nExecutable: {}\nWorkspace: {workspace}\nPrompt: {} bytes\nLimits: {}s timeout; {} bytes captured output\nNo agent started; no job data created.\nNot a sandbox: a real run may use paid providers, network and credentials, and modify files.\nTask verification: not performed.",
            label(&record["executable"]),
            record["prompt"]["bytes"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| "not recorded".into()),
            record["limits"]["timeout_seconds"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| "not recorded".into()),
            record["limits"]["max_output_bytes"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| "not recorded".into()),
        );
    }

    let status = match record["status"].as_str() {
        Some("process_succeeded") => "process succeeded".to_owned(),
        Some("running") => "recorded running (record data, not a live process check)".to_owned(),
        Some("not_completed") => "not completed".to_owned(),
        _ => label(&record["status"]),
    };
    let duration = record["started_at_unix_seconds"]
        .as_u64()
        .zip(record["finished_at_unix_seconds"].as_u64())
        .and_then(|(start, finish)| finish.checked_sub(start))
        .map(|seconds| format!("{seconds}s"))
        .unwrap_or_else(|| "not recorded".into());
    let mut output = format!(
        "Agent: {agent}\nModel: {}\nWorkspace: {workspace}\nDuration: {duration}\nStatus: {status}",
        label(&record["protocol"]["model"]),
    );
    if record["status"].as_str() == Some("not_completed") {
        output.push_str(&format!(
            "\nProcess outcome: {}",
            label(&record["process"]["outcome"])
        ));
    }
    let footer = format!(
        "\n\nRetained answer: {}\nJob directory: {}\nTask verification: not performed.",
        label(&record["artifacts"]["answer"]),
        label(&record["job_directory"]),
    );
    match report
        .answer
        .as_deref()
        .filter(|answer| !answer.trim().is_empty())
    {
        Some(answer) => {
            let complete = record["status"].as_str() == Some("process_succeeded")
                && record["answer"]["partial"].as_bool() != Some(true);
            output.push_str(if complete {
                "\n\nAnswer:\n"
            } else {
                "\n\nPartial answer (job did not complete):\n"
            });
            let notice = "\n[Display truncated; full retained answer is at the path below.]";
            let budget = DISPLAY_LIMIT.saturating_sub(output.len() + footer.len() + notice.len());
            let (answer, truncated) = escaped(answer, true, budget);
            output.push_str(&answer);
            if truncated {
                output.push_str(notice);
            }
        }
        None => output.push_str("\n\nNo assistant answer is available in the retained job data."),
    }
    output.push_str(&footer);
    output
}

fn progress_line(progress: Progress) -> String {
    match progress {
        Progress::Prepared {
            agent,
            job_directory,
        } => format!(
            "Prepared {} job: {}\n",
            agent.command(),
            inline(&job_directory.to_string_lossy(), PROGRESS_LIMIT - 128),
        ),
        Progress::Started => "Agent process started.\n".into(),
        Progress::Elapsed(elapsed) => format!("Elapsed: {}s.\n", elapsed.as_secs()),
    }
}

fn write_once(writer: &mut impl Write, failed: &mut bool, line: &[u8]) {
    if *failed {
        return;
    }
    // No write_all, flush, retry, or WouldBlock loop at the capture boundary.
    if !matches!(writer.write(line), Ok(written) if written == line.len()) {
        *failed = true;
    }
}

#[cfg(target_os = "linux")]
fn progress_target_supported(source_fd: std::os::fd::RawFd, stdout_fd: std::os::fd::RawFd) -> bool {
    let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(source_fd, metadata.as_mut_ptr()) } != 0 {
        return false;
    }
    let metadata = unsafe { metadata.assume_init() };
    let flags = unsafe { libc::fcntl(source_fd, libc::F_GETFL) };
    if flags < 0 {
        return false;
    }
    if metadata.st_mode & libc::S_IFMT != libc::S_IFREG {
        return true;
    }
    if flags & libc::O_APPEND == 0 {
        return false;
    }
    let mut stdout_metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(stdout_fd, stdout_metadata.as_mut_ptr()) } != 0 {
        return false;
    }
    let stdout_metadata = unsafe { stdout_metadata.assume_init() };
    if metadata.st_dev != stdout_metadata.st_dev || metadata.st_ino != stdout_metadata.st_ino {
        return true;
    }
    let stdout_flags = unsafe { libc::fcntl(stdout_fd, libc::F_GETFL) };
    stdout_flags >= 0 && stdout_flags & libc::O_APPEND != 0
}

#[cfg(target_os = "linux")]
fn reopen_progress(
    source_fd: std::os::fd::RawFd,
    stdout_fd: std::os::fd::RawFd,
) -> io::Result<File> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;
    // A separate OFD does not advance inherited stderr/stdout offsets. Later
    // non-append writes could overwrite progress and leave a stale suffix, even
    // through independent opens or hard links to the same device/inode.
    if !progress_target_supported(source_fd, stdout_fd) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "progress target has unsafe or unknown output offsets",
        ));
    }
    // Reopening procfs makes a separate open-file description. dup/F_SETFL
    // would change the inherited stderr's flags. Supported files stay append-only.
    OpenOptions::new()
        .append(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOCTTY)
        .open(format!("/proc/self/fd/{source_fd}"))
}

/// Best-effort newline progress on a separately opened nonblocking stderr.
/// A failed, short or backpressured write disables further progress, not the job.
/// Regular-file stderr must already be append-opened; inherited flags never change.
/// Stdout aliasing that file must also be append-opened, even on a separate OFD.
pub struct StderrProgress {
    writer: Option<File>,
    initialized: bool,
    failed: bool,
}

impl Default for StderrProgress {
    fn default() -> Self {
        Self::new()
    }
}

impl StderrProgress {
    /// Lazy: a preview or preflight failure never opens or writes stderr here.
    pub fn new() -> Self {
        Self {
            writer: None,
            initialized: false,
            failed: false,
        }
    }

    pub fn observe(&mut self, progress: Progress) {
        if self.failed {
            return;
        }
        if !self.initialized {
            self.initialized = true;
            #[cfg(target_os = "linux")]
            {
                self.writer = reopen_progress(libc::STDERR_FILENO, libc::STDOUT_FILENO).ok();
            }
            if self.writer.is_none() {
                self.failed = true;
                return;
            }
        }
        if let Some(writer) = &mut self.writer {
            write_once(writer, &mut self.failed, progress_line(progress).as_bytes());
        }
        if self.failed {
            self.writer = None;
        }
    }

    pub fn failed(&self) -> bool {
        self.failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::Agent;
    use serde_json::json;
    #[cfg(target_os = "linux")]
    use std::os::fd::AsRawFd;
    use std::path::PathBuf;
    use std::time::Duration;

    fn report(status: &str, answer: Option<&str>) -> RunReport {
        RunReport {
            cli_exit_code: 0,
            summary: json!({
                "status": status, "agent": "djinn", "workspace": "/project",
                "executable": "/bin/djinn", "protocol": {"model": "chosen-model"},
                "prompt": {"bytes": 122},
                "limits": {"timeout_seconds": 600, "max_output_bytes": 4194304},
                "started_at_unix_seconds": 10, "finished_at_unix_seconds": 17,
                "job_directory": "/project/.coven/jobs/job-one",
                "artifacts": {"answer": "/project/.coven/jobs/job-one/answer.txt"},
                "answer": {"partial": status != "process_succeeded"},
                "process": {"outcome": "timeout"}
            }),
            answer: answer.map(str::to_owned),
        }
    }

    #[test]
    fn run_has_multiline_answer_and_concise_metadata_not_json() {
        let report = report("process_succeeded", Some("First line\n\tSecond line\n"));
        let original = report.summary.clone();
        let text = render_human(&report);
        assert!(text.contains("Status: process succeeded"));
        assert!(text.contains("Model: chosen-model"));
        assert!(text.contains("Duration: 7s"));
        assert!(text.contains("Answer:\nFirst line\n\tSecond line\n"));
        assert!(text.contains("Retained answer: /project/.coven/jobs/job-one/answer.txt"));
        assert!(text.ends_with("Task verification: not performed."));
        assert!(!text.contains("task verified"));
        assert_eq!(report.summary, original);
        assert_eq!(
            report.answer.as_deref(),
            Some("First line\n\tSecond line\n")
        );
    }

    #[test]
    fn preview_shows_limits_and_no_spawn_or_storage_claim() {
        let text = render_human(&report("preflight", None));
        assert!(text.contains("Dry run: djinn"));
        assert!(text.contains("Executable: /bin/djinn"));
        assert!(text.contains("Prompt: 122 bytes"));
        assert!(text.contains("600s timeout; 4194304 bytes captured output"));
        assert!(text.contains("No agent started; no job data created."));
        assert!(text.contains("Not a sandbox"));
        assert!(!text.contains("Retained answer:"));
    }

    #[test]
    fn failure_partial_answer_and_missing_show_answer_are_honest() {
        let mut failure = report("not_completed", Some("Work stopped here"));
        failure.cli_exit_code = 1;
        let text = render_human(&failure);
        assert!(text.contains("Partial answer (job did not complete):\nWork stopped here"));
        assert!(text.contains("Process outcome: timeout"));
        let mut retained = report("running", None);
        retained
            .summary
            .as_object_mut()
            .unwrap()
            .remove("finished_at_unix_seconds");
        let text = render_human(&retained);
        assert!(text.contains("record data, not a live process check"));
        assert!(text.contains("No assistant answer is available"));
        assert!(text.contains("Workspace: /project"));
        assert!(text.contains("Duration: not recorded"));
    }

    #[test]
    fn terminal_controls_bidi_osc_and_label_newlines_are_escaped_not_stripped() {
        let raw = "cafe\u{e9}\n\tok\r\x1b]52;c;clipboard\x07\u{202e}\u{85}\u{2028}\u{2029}";
        let mut report = report("process_succeeded", Some(raw));
        report.summary["workspace"] = json!("/bad\npath\x1b[2J\u{202e}");
        report.summary["protocol"]["model"] = json!("model\r\x1b]0;title\x07");
        let original = report.summary.clone();
        let text = render_human(&report);
        for bad in [
            '\r', '\x1b', '\x07', '\u{202e}', '\u{85}', '\u{2028}', '\u{2029}',
        ] {
            assert!(!text.contains(bad));
        }
        assert!(text.contains("cafe\u{e9}\n\tok\\r\\u{1b}]52;c;clipboard"));
        assert!(text.contains("Workspace: /bad\\npath\\u{1b}[2J\\u{202e}"));
        assert_eq!(report.answer.as_deref(), Some(raw));
        assert_eq!(report.summary, original);
    }

    #[test]
    fn display_cap_preserves_utf8_and_points_to_unmodified_retained_answer() {
        let raw = format!(
            "{}{}",
            "\u{e9}".repeat(DISPLAY_LIMIT / 3),
            "\x1b".repeat(DISPLAY_LIMIT / 3)
        );
        let report = report("process_succeeded", Some(&raw));
        let text = render_human(&report);
        assert!(text.len() <= DISPLAY_LIMIT);
        assert!(text.contains("Display truncated; full retained answer is at the path below."));
        assert!(text.contains("/project/.coven/jobs/job-one/answer.txt"));
        assert_eq!(report.answer.as_deref(), Some(raw.as_str()));
        assert_eq!(
            escaped("\u{e9}\u{e9}", true, 3),
            ("\u{e9}".to_owned(), true)
        );
    }

    #[test]
    fn progress_is_one_bounded_sanitized_line_and_contains_no_answer() {
        let line = progress_line(Progress::Prepared {
            agent: Agent::Djinn,
            job_directory: PathBuf::from(format!("/bad\n\x1b\u{202e}{}", "x".repeat(8192))),
        });
        assert!(line.len() <= PROGRESS_LIMIT);
        assert_eq!(line.matches('\n').count(), 1);
        assert!(!line.contains('\x1b'));
        assert!(!line.contains('\u{202e}'));
        assert_eq!(progress_line(Progress::Started), "Agent process started.\n");
        assert_eq!(
            progress_line(Progress::Elapsed(Duration::from_secs(5))),
            "Elapsed: 5s.\n"
        );
    }

    #[test]
    fn broken_backpressured_and_short_writes_disable_without_retry_or_panic() {
        struct Writer {
            kind: Option<io::ErrorKind>,
            calls: usize,
        }
        impl Write for Writer {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                self.calls += 1;
                match self.kind {
                    Some(kind) => Err(io::Error::from(kind)),
                    None => Ok(1),
                }
            }
            fn flush(&mut self) -> io::Result<()> {
                panic!("progress must not flush")
            }
        }
        for kind in [
            Some(io::ErrorKind::BrokenPipe),
            Some(io::ErrorKind::WouldBlock),
            None,
        ] {
            let mut writer = Writer { kind, calls: 0 };
            let mut failed = false;
            write_once(&mut writer, &mut failed, b"Agent started.\n");
            write_once(&mut writer, &mut failed, b"Agent running.\n");
            assert!(failed);
            assert_eq!(writer.calls, 1);
        }
        let mut sink = StderrProgress {
            writer: None,
            initialized: true,
            failed: true,
        };
        sink.observe(Progress::Started);
        assert!(sink.failed());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn progress_reopen_does_not_mutate_original_pipe_flags() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let mut fds = [-1; 2];
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        let _read = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        let before = unsafe { libc::fcntl(write.as_raw_fd(), libc::F_GETFL) };
        assert!(progress_target_supported(write.as_raw_fd(), -1));
        let reopened = reopen_progress(write.as_raw_fd(), -1).unwrap();
        let after = unsafe { libc::fcntl(write.as_raw_fd(), libc::F_GETFL) };
        let flags = unsafe { libc::fcntl(reopened.as_raw_fd(), libc::F_GETFL) };
        assert_eq!(before, after);
        assert_eq!(after & libc::O_NONBLOCK, 0);
        assert_ne!(flags & libc::O_NONBLOCK, 0);
        assert_ne!(flags & libc::O_APPEND, 0);
        assert_ne!(
            unsafe { libc::fcntl(reopened.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
    }

    #[cfg(target_os = "linux")]
    fn descriptor_test_dir() -> tempfile::TempDir {
        let root = std::env::var_os("TMPDIR")
            .expect("descriptor tests require the QA-provided disk-backed TMPDIR");
        tempfile::Builder::new()
            .prefix("coven-progress-")
            .tempdir_in(root)
            .unwrap()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nonappend_regular_stderr_is_rejected_before_subsequent_error_writes() {
        let directory = descriptor_test_dir();
        let path = directory.path().join("stderr.log");
        let mut stderr = File::create_new(&path).unwrap();
        stderr.write_all(b"existing user bytes\n").unwrap();
        let before = unsafe { libc::fcntl(stderr.as_raw_fd(), libc::F_GETFL) };
        assert_eq!(before & libc::O_APPEND, 0);
        assert!(!progress_target_supported(
            stderr.as_raw_fd(),
            stderr.as_raw_fd()
        ));
        assert!(reopen_progress(stderr.as_raw_fd(), stderr.as_raw_fd()).is_err());
        assert_eq!(
            unsafe { libc::fcntl(stderr.as_raw_fd(), libc::F_GETFL) },
            before
        );
        stderr.write_all(b"[ERROR] fixed\n").unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"existing user bytes\n[ERROR] fixed\n"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn merged_nonappend_output_has_no_progress_suffix_after_short_report() {
        let directory = descriptor_test_dir();
        let path = directory.path().join("merged.log");
        let mut stdout = File::create_new(&path).unwrap();
        // Like shell 2>&1, this duplicate shares stdout's original OFD/offset.
        let stderr = stdout.try_clone().unwrap();
        stdout.write_all(b"existing user bytes\n").unwrap();
        let before = unsafe { libc::fcntl(stderr.as_raw_fd(), libc::F_GETFL) };
        assert!(reopen_progress(stderr.as_raw_fd(), stdout.as_raw_fd()).is_err());
        stdout.write_all(b"OK\n").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"existing user bytes\nOK\n");
        assert_eq!(
            unsafe { libc::fcntl(stderr.as_raw_fd(), libc::F_GETFL) },
            before
        );
        assert_eq!(
            unsafe { libc::fcntl(stdout.as_raw_fd(), libc::F_GETFL) },
            before
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn append_opened_regular_output_preserves_progress_and_original_flags() {
        for independent in [false, true] {
            let directory = descriptor_test_dir();
            let path = directory.path().join("append.log");
            let mut stderr = std::fs::OpenOptions::new()
                .append(true)
                .create_new(true)
                .open(&path)
                .unwrap();
            let mut stdout = if independent {
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap()
            } else {
                stderr.try_clone().unwrap()
            };
            stderr.write_all(b"existing user bytes\n").unwrap();
            let before = unsafe { libc::fcntl(stderr.as_raw_fd(), libc::F_GETFL) };
            assert_ne!(before & libc::O_APPEND, 0);
            assert_eq!(before & libc::O_NONBLOCK, 0);
            assert!(progress_target_supported(
                stderr.as_raw_fd(),
                stdout.as_raw_fd()
            ));
            let mut progress = reopen_progress(stderr.as_raw_fd(), stdout.as_raw_fd()).unwrap();
            let mut failed = false;
            write_once(&mut progress, &mut failed, b"Agent process started.\n");
            assert!(!failed);
            stderr.write_all(b"[ERROR] fixed\n").unwrap();
            stdout.write_all(b"OK\n").unwrap();
            assert_eq!(
                std::fs::read(&path).unwrap(),
                b"existing user bytes\nAgent process started.\n[ERROR] fixed\nOK\n"
            );
            assert_eq!(
                unsafe { libc::fcntl(stderr.as_raw_fd(), libc::F_GETFL) },
                before
            );
            assert_eq!(
                unsafe { libc::fcntl(stdout.as_raw_fd(), libc::F_GETFL) },
                before
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn independently_opened_nonappend_stdout_alias_rejects_progress_without_stale_suffix() {
        for hard_link in [false, true] {
            let directory = descriptor_test_dir();
            let path = directory.path().join("merged.log");
            let mut stdout = File::create_new(&path).unwrap();
            let stderr_path = if hard_link {
                let alias = directory.path().join("stderr-link.log");
                std::fs::hard_link(&path, &alias).unwrap();
                alias
            } else {
                path.clone()
            };
            let stderr = std::fs::OpenOptions::new()
                .append(true)
                .open(stderr_path)
                .unwrap();
            stdout.write_all(b"existing user bytes\n").unwrap();
            let stdout_flags = unsafe { libc::fcntl(stdout.as_raw_fd(), libc::F_GETFL) };
            let stderr_flags = unsafe { libc::fcntl(stderr.as_raw_fd(), libc::F_GETFL) };
            assert_eq!(stdout_flags & libc::O_APPEND, 0);
            assert_ne!(stderr_flags & libc::O_APPEND, 0);
            assert!(!progress_target_supported(
                stderr.as_raw_fd(),
                stdout.as_raw_fd()
            ));
            assert!(reopen_progress(stderr.as_raw_fd(), stdout.as_raw_fd()).is_err());
            stdout.write_all(b"OK\n").unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"existing user bytes\nOK\n");
            assert_eq!(
                unsafe { libc::fcntl(stdout.as_raw_fd(), libc::F_GETFL) },
                stdout_flags
            );
            assert_eq!(
                unsafe { libc::fcntl(stderr.as_raw_fd(), libc::F_GETFL) },
                stderr_flags
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn distinct_output_file_supports_progress_but_unknown_stdout_fails_closed() {
        let directory = descriptor_test_dir();
        let path = directory.path().join("stderr.log");
        let stderr = std::fs::OpenOptions::new()
            .append(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        let mut stdout = File::create_new(directory.path().join("stdout.log")).unwrap();
        assert!(!progress_target_supported(stderr.as_raw_fd(), -1));
        assert!(reopen_progress(stderr.as_raw_fd(), -1).is_err());
        assert!(progress_target_supported(
            stderr.as_raw_fd(),
            stdout.as_raw_fd()
        ));
        let mut progress = reopen_progress(stderr.as_raw_fd(), stdout.as_raw_fd()).unwrap();
        let mut failed = false;
        write_once(&mut progress, &mut failed, b"Agent process started.\n");
        assert!(!failed);
        stdout.write_all(b"OK\n").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"Agent process started.\n");
        assert_eq!(
            std::fs::read(directory.path().join("stdout.log")).unwrap(),
            b"OK\n"
        );
    }
}
