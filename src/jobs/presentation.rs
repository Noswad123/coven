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

fn retained_footer(report: &RunReport) -> String {
    let (answer, directory) = match &report.location {
        Some(directory) => (
            inline(
                &directory.join("answer.txt").to_string_lossy(),
                INLINE_LIMIT,
            ),
            inline(&directory.to_string_lossy(), INLINE_LIMIT),
        ),
        None => (
            label(&report.summary["artifacts"]["answer"]),
            label(&report.summary["job_directory"]),
        ),
    };
    format!(
        "\n\nRetained answer: {answer}\nJob directory: {directory}\nTask verification: not performed."
    )
}

/// Render a bounded terminal-safe view without a final LF. JSON is deliberately
/// not used to escape assistant prose: printable Unicode, LF and TAB are kept.
pub fn render_human(report: &RunReport) -> String {
    let record = &report.summary;
    if record["record_kind"].as_str() == Some("managed_run") {
        return render_managed_human(report);
    }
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
    let footer = retained_footer(report);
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

fn render_managed_human(report: &RunReport) -> String {
    let record = &report.summary;
    let seconds = record["limits"]["timeout_seconds"]
        .as_u64()
        .map(|n| n.to_string())
        .unwrap_or_else(|| "not recorded".into());
    let bytes = record["limits"]["max_output_bytes"]
        .as_u64()
        .map(|n| n.to_string())
        .unwrap_or_else(|| "not recorded".into());
    let limits = format!(
        "Whole-run deadline: {seconds}s; captured output cap per leaf: {bytes} bytes.\nManaged task: 8 KiB; each contribution/synthesis answer: 24 KiB; generated prompt: 64 KiB.",
    );
    let caution = "Shared workspace: read-only work is requested, not enforced; no automatic merge.\nNot a sandbox or a provider-call cap; backends may delegate.";
    if record["status"].as_str() == Some("preflight") {
        return format!(
            "Managed run dry run\nWorkspace: {}\nSelected agent: {}\nPlan: 2 parallel contributors, then 1 synthesis; up to 3 direct agent jobs.\n{limits}\n{caution}\nNo agent started; no job data created.\nTask verification: not performed.",
            label(&record["workspace"]),
            label(&record["agent"]),
        );
    }
    let status = match record["status"].as_str() {
        Some("managed_completed") => "managed workflow completed",
        Some("managed_partial") => "managed workflow partial",
        Some("managed_cancelled") => "managed workflow cancelled",
        Some("managed_timed_out") => "managed workflow timed out",
        Some("running") => "recorded running (not a live process check)",
        _ => "unknown recorded workflow state",
    };
    let duration = record["started_at_unix_seconds"]
        .as_u64()
        .zip(record["finished_at_unix_seconds"].as_u64())
        .and_then(|(start, finish)| finish.checked_sub(start))
        .map(|n| format!("{n}s"))
        .unwrap_or_else(|| "not recorded".into());
    let mut text = format!(
        "Managed run\nWorkspace: {}\nSelected agent: {}\nDuration: {duration}\nStatus: {status}\nCoordinator outcome (recorded): {}\nWorkflow status (recorded): {}\n{limits}\n{caution}",
        label(&record["workspace"]),
        label(&record["agent"]),
        label(&record["coordinator"]["outcome"]),
        label(&record["workflow"]["status"]),
    );
    if let Some(reason) = record["workflow"]["reason"].as_str() {
        text.push_str(&format!("\nWorkflow reason: {}", inline(reason, 256)));
    }
    if let Some(roles) = record["workflow"]["roles"].as_array() {
        text.push_str("\nRoles (recorded, not a live check):");
        for role in roles.iter().take(3) {
            text.push_str(&format!(
                "\n- {}: {}; job {}",
                label(&role["role"]),
                label(&role["status"]),
                label(&role["job_id"]),
            ));
        }
    }
    let footer = retained_footer(report);
    if let Some(answer) = report
        .answer
        .as_deref()
        .filter(|answer| !answer.trim().is_empty())
    {
        text.push_str(
            if record["status"].as_str() == Some("managed_completed")
                && record["answer"]["partial"].as_bool() != Some(true)
            {
                "\n\nManaged synthesis answer:\n"
            } else {
                "\n\nPartial managed answer (workflow incomplete):\n"
            },
        );
        let notice = "\n[Display truncated; full retained answer is at the path below.]";
        let budget = DISPLAY_LIMIT.saturating_sub(text.len() + footer.len() + notice.len());
        let (answer, truncated) = escaped(answer, true, budget);
        text.push_str(&answer);
        if truncated {
            text.push_str(notice);
        }
    } else {
        text.push_str("\n\nNo managed answer is available in the retained job data.");
    }
    text.push_str(&footer);
    text
}

/// A single optional run-only notice. Never display the inherited context itself.
pub fn render_lineage_warning(record: &Value) -> Option<String> {
    let lineage = &record["lineage"];
    let detached = lineage["association"].as_str() == Some("detached");
    let unavailable = lineage["propagation"]["status"].as_str() == Some("unavailable");
    if !detached && !unavailable {
        return None;
    }
    let mut text = String::from("Lineage warning:");
    if detached {
        text.push_str(&format!(
            " detached ({})",
            inline(
                lineage["diagnostic"]
                    .as_str()
                    .unwrap_or("reason_not_recorded"),
                256,
            )
        ));
    }
    if unavailable {
        if detached {
            text.push(';');
        }
        text.push_str(&format!(
            " context propagation unavailable ({})",
            inline(
                lineage["propagation"]["diagnostic"]
                    .as_str()
                    .unwrap_or("reason_not_recorded"),
                256,
            )
        ));
    }
    text.push_str(". Association data is unauthenticated, not authority.");
    Some(text)
}

/// Fixed projection of the read-only `coven.job-children.v1` envelope. No answer,
/// artifact paths, provider errors or live-process conclusions are rendered.
pub fn render_children_human(record: &Value) -> String {
    let inspection = &record["inspection"];
    let tracking = inspection["tracking_available"].as_bool() == Some(true);
    let complete = inspection["complete"].as_bool() == Some(true);
    let count = |key: &str| {
        record["counts"][key]
            .as_u64()
            .map(|n| n.to_string())
            .unwrap_or_else(|| "unknown".into())
    };
    let mut text = format!(
        "Recorded child associations\nParent job: {}\nInspection: {}",
        label(&record["parent_job_id"]),
        if !tracking {
            "unavailable"
        } else if complete {
            "complete record scan"
        } else {
            "partial record scan"
        },
    );
    if !tracking {
        text.push_str("\nLineage tracking unavailable; child count cannot be established.");
    } else {
        text.push_str(&format!("\nProjected child rows: {}", count("children")));
    }
    text.push_str(&format!(
        "\nScan counts: {} entries examined; {} record bytes read; {} unknown child results.\nSkipped: {} irrelevant; {} nonchildren; {} legacy; {} unsafe/unreadable; {} unreadable initial; {} malformed initial.",
        count("examined_entries"), count("record_bytes_read"), count("unknown_child_results"),
        count("irrelevant_entries"), count("nonchildren"), count("legacy_entries"),
        count("unsafe_or_unreadable_entries"), count("unreadable_initial_records"), count("malformed_initial_records"),
    ));
    if let Some(rows) = record["children"]
        .as_array()
        .filter(|rows| !rows.is_empty())
    {
        text.push_str("\n\nJob ID | Record status | Exit code | Answer | Diagnostic");
        for row in rows {
            let status = match row["status"].as_str() {
                Some("recorded_running") => "recorded running (not a live check)",
                Some("process_succeeded") => "process succeeded",
                Some("not_completed") => "not completed",
                Some("managed_completed") => "managed workflow completed",
                Some("managed_partial") => "managed workflow partial",
                Some("managed_cancelled") => "managed workflow cancelled",
                Some("managed_timed_out") => "managed workflow timed out",
                _ => "unknown",
            };
            let exit = row["exit_code"]
                .as_i64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| "unknown".into());
            let answer = match row["answer_available"].as_bool() {
                Some(true) if row["answer_partial"].as_bool() == Some(true) => {
                    "available (partial)"
                }
                Some(true) => "available",
                Some(false) => "not available",
                None => "unknown",
            };
            let diagnostic = inline(row["diagnostic"].as_str().unwrap_or("-"), 256);
            text.push_str(&format!(
                "\n{} | {status} | {exit} | {answer} | {diagnostic}",
                label(&row["job_id"])
            ));
        }
    } else if tracking && complete {
        text.push_str("\n\nNo registered direct child records found in this scan.");
    } else {
        text.push_str("\n\nNo child rows available; coverage is incomplete or unavailable.");
    }
    if let Some(reasons) = inspection["reasons"]
        .as_array()
        .filter(|reasons| !reasons.is_empty())
    {
        text.push_str("\n\nInspection diagnostics:");
        for reason in reasons {
            text.push_str("\n- ");
            text.push_str(&inline(reason.as_str().unwrap_or("unknown_reason"), 256));
        }
    }
    text.push_str("\n\nCoverage: registered direct child records only, not all subprocesses or delegated work.\nAssociation: unauthenticated data, not authority.\nLiveness: not checked; recorded running does not establish a live process.\nRecord reads are nontransactional; task verification is not performed.");
    text
}

/// Metadata-only projection of `coven.job-list.v1`; workspaces are labels, not reads.
pub fn render_list_human(record: &Value) -> String {
    let healthy = record["inspection"]["suggested_exit_code"].as_u64() == Some(0);
    let cell = |value: &Value| inline(value.as_str().unwrap_or("not recorded"), 1024);
    let observed = record["observed_total"]
        .as_u64()
        .map(|n| n.to_string())
        .unwrap_or_else(|| "unknown".into());
    let more = match record["has_more"].as_bool() {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    };
    let mut text = format!(
        "Job history (record metadata)\nStore: {}\nInspection: {}\nCoverage: {}\nObserved job entries: {observed}; more results: {more}",
        label(&record["root"]),
        if healthy {
            "healthy"
        } else {
            "partial or unavailable"
        },
        if record["coverage"]["complete"].as_bool() == Some(true) {
            "examined namespace complete"
        } else {
            "bounded/incomplete namespace scan"
        },
    );
    if let Some(rows) = record["jobs"].as_array().filter(|rows| !rows.is_empty()) {
        text.push_str("\n\nID | Recorded status | Created (unix s) | Duration | Agent | Model | Workspace (data) | Parent | Diagnostic");
        for row in rows.iter().take(256) {
            let status = match row["status"].as_str() {
                Some("recorded_running") => "recorded running (not live)",
                Some("process_succeeded") => "process succeeded",
                Some("not_completed") => "not completed",
                Some("managed_completed") => "managed workflow completed",
                Some("managed_partial") => "managed workflow partial",
                Some("managed_cancelled") => "managed workflow cancelled",
                Some("managed_timed_out") => "managed workflow timed out",
                _ => "unknown",
            };
            let created = row["created_at_unix_seconds"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| "unknown".into());
            let duration = row["duration_seconds"]
                .as_u64()
                .map(|n| format!("{n}s"))
                .unwrap_or_else(|| "unknown".into());
            text.push_str(&format!(
                "\n{} | {status} | {created} | {duration} | {} | {} | {} | {} | {}",
                cell(&row["id"]),
                cell(&row["agent"]),
                cell(&row["model"]),
                cell(&row["workspace_data"]),
                cell(&row["parent_id"]),
                cell(&row["diagnostic"]),
            ));
        }
    } else {
        text.push_str(
            if healthy && record["coverage"]["complete"].as_bool() == Some(true) {
                "\n\nNo recorded job entries found in the selected store."
            } else {
                "\n\nNo rows available; inspection or coverage is incomplete."
            },
        );
    }
    if let Some(diagnostics) = record["inspection"]["diagnostics"]
        .as_array()
        .filter(|v| !v.is_empty())
    {
        text.push_str("\n\nInspection diagnostics:");
        for diagnostic in diagnostics {
            text.push_str(&format!(
                "\n- {}",
                inline(diagnostic.as_str().unwrap_or("unknown"), 256)
            ));
        }
    }
    text.push_str("\n\nRecorded states are not liveness checks; associations are unauthenticated data.\nTask verification: not performed.");
    text
}

/// Migration report contract: root/workspace/dry_run, entries of id/status/diagnostic,
/// optional classification counts, and inspection diagnostics/suggested_exit_code.
pub fn render_migration_human(record: &Value) -> String {
    let healthy = record["inspection"]["suggested_exit_code"].as_u64() == Some(0);
    let mode = match record["dry_run"].as_bool() {
        Some(true) => "preview; no history moved",
        Some(false) => "migration report",
        None => "not recorded",
    };
    let mut text = format!(
        "Job history migration\nMode: {mode}\nWorkspace: {}\nStore: {}\nInspection: {}",
        label(&record["workspace"]),
        label(&record["root"]),
        if healthy {
            "healthy"
        } else {
            "partial or unavailable"
        },
    );
    for key in [
        "planned",
        "migrated",
        "already_present",
        "conflict",
        "failed",
        "skipped",
        "partial",
    ] {
        if let Some(count) = record["counts"][key].as_u64() {
            text.push_str(&format!("\n{key}: {count}"));
        }
    }
    if let Some(entries) = record["entries"]
        .as_array()
        .filter(|entries| !entries.is_empty())
    {
        text.push_str("\n\nID | Migration result | Diagnostic");
        for entry in entries.iter().take(256) {
            let status = match entry["status"].as_str() {
                Some("planned") => "planned",
                Some("migrated") => "migrated",
                Some("already_present") => "already present",
                Some("conflict") => "conflict",
                Some("failed") => "failed",
                Some("skipped") => "skipped",
                Some("partial") => "partial",
                _ => "unknown",
            };
            text.push_str(&format!(
                "\n{} | {status} | {}",
                label(&entry["id"]),
                inline(entry["diagnostic"].as_str().unwrap_or("-"), 256)
            ));
        }
    } else {
        text.push_str("\n\nNo migration entries reported.");
    }
    if let Some(diagnostics) = record["inspection"]["diagnostics"]
        .as_array()
        .filter(|v| !v.is_empty())
    {
        text.push_str("\n\nInspection diagnostics:");
        for diagnostic in diagnostics {
            text.push_str(&format!(
                "\n- {}",
                inline(diagnostic.as_str().unwrap_or("unknown"), 256)
            ));
        }
    }
    text.push_str("\n\nMigration results describe filesystem data, not verified tasks or authenticated associations.");
    text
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
        Progress::ManagedRoleStarted { role } => {
            format!("Managed role started: {}\n", inline(role, 512))
        }
        Progress::ManagedRoleFinished { role, status } => format!(
            "Managed role finished: {} ({})\n",
            inline(role, 512),
            inline(status, 512),
        ),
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
            location: None,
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
    fn physical_location_overrides_historical_footer_paths_without_rewriting_metadata() {
        for mut report in [
            report("process_succeeded", Some("answer")),
            managed_report("managed_completed", Some("answer")),
        ] {
            let original = report.summary.clone();
            report.location = Some(PathBuf::from("/new-home/jobs/job-one"));
            let text = render_human(&report);
            assert!(text.contains("Retained answer: /new-home/jobs/job-one/answer.txt"));
            assert!(text.contains("Job directory: /new-home/jobs/job-one"));
            assert!(!text.contains("/project/.coven/jobs/job-one/answer.txt"));
            assert_eq!(report.summary, original);
        }
    }

    #[test]
    fn list_is_safe_record_metadata_with_partial_query_diagnostics() {
        let record = json!({
            "contract": "coven.job-list.v1", "root": "/data/coven/jobs", "observed_total": 1,
            "has_more": true, "coverage": {"complete": false},
            "inspection": {"suggested_exit_code": 1, "diagnostics": ["bad\x1brecord"]},
            "jobs": [{"id": "job-example", "status": "recorded_running", "created_at_unix_seconds": 123,
                "duration_seconds": null, "agent": "djinn", "model": "model\u{202e}",
                "workspace_data": "/deleted\nworkspace", "parent_id": "job-parent", "diagnostic": null,
                "answer": "not displayed", "provider_error": "not displayed either"}]
        });
        let text = render_list_human(&record);
        assert!(text.contains("Inspection: partial or unavailable"));
        assert!(text.contains("bounded/incomplete namespace scan"));
        assert!(text.contains("recorded running (not live)"));
        assert!(text.contains("/deleted\\nworkspace"));
        assert!(text.contains("model\\u{202e}"));
        assert!(text.contains("bad\\u{1b}record"));
        assert!(!text.contains('\x1b'));
        assert!(!text.contains("not displayed"));
        assert!(text.contains("associations are unauthenticated data"));
        assert!(!text.ends_with('\n'));
    }

    #[test]
    fn migration_report_distinguishes_preview_classifications_and_query_health() {
        let record = json!({"contract": "coven.job-migration.v1", "root": "/data/coven/jobs", "workspace": "/project", "dry_run": true, "applied": false,
            "counts": {"planned": 1, "migrated": 0, "already_present": 1, "conflict": 1, "failed": 0, "skipped": 0, "partial": 1},
            "entries": [{"id": "job-a", "status": "planned"},
                {"id": "job-b", "status": "already_present"},
                {"id": "job-c\x1b", "status": "conflict", "diagnostic": "different\rdata"},
                {"id": "job-d", "status": "partial", "diagnostic": "partial_copy"}],
            "inspection": {"partial": true, "complete": false, "suggested_exit_code": 1, "diagnostics": ["conflict"]}});
        let text = render_migration_human(&record);
        assert!(text.contains("preview; no history moved"));
        assert!(text.contains("Inspection: partial or unavailable"));
        assert!(text.contains("job-a | planned"));
        assert!(text.contains("job-b | already present"));
        assert!(text.contains("job-c\\u{1b} | conflict | different\\rdata"));
        assert!(text.contains("\npartial: 1"));
        assert!(text.contains("job-d | partial | partial_copy"));
        assert!(!text.contains('\x1b'));
        assert!(text.contains("not verified tasks or authenticated associations"));
        let mut applied = record;
        applied["dry_run"] = json!(false);
        applied["applied"] = json!(true);
        applied["entries"][0]["status"] = json!("migrated");
        applied["counts"]["planned"] = json!(0);
        applied["counts"]["migrated"] = json!(1);
        assert!(render_migration_human(&applied).contains("job-a | migrated"));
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

    fn managed_report(status: &str, answer: Option<&str>) -> RunReport {
        let mut report = report(status, answer);
        report.summary["record_kind"] = json!("managed_run");
        report.summary["answer"]["partial"] = json!(status != "managed_completed");
        report.summary["adapter"] = json!("coven-managed-v1");
        let workflow_status = match status {
            "preflight" => "planned",
            "managed_completed" => "completed",
            "running" => "running",
            _ => "partial",
        };
        report.summary["workflow"] = json!({
            "version": 1, "kind": "two_contributors_synthesis_v1", "workers": 2,
            "max_direct_agent_jobs": 3, "status": workflow_status, "reason": null,
            "roles": [
                {"role": "contributor_a", "status": "completed", "job_id": "job-a"},
                {"role": "contributor_b", "status": "completed", "job_id": "job-b"},
                {"role": "synthesis", "status": if status == "managed_completed" { "completed" } else { "not_started" }, "job_id": null}
            ]
        });
        report.summary["coordinator"] =
            json!({"outcome": if status == "managed_completed" { "completed" } else { "error" }});
        report
    }

    #[test]
    fn managed_preview_distinguishes_direct_job_limits_from_provider_and_sandbox_claims() {
        let text = render_human(&managed_report("preflight", None));
        assert!(
            text.contains("2 parallel contributors, then 1 synthesis; up to 3 direct agent jobs")
        );
        assert!(
            text.contains("Whole-run deadline: 600s; captured output cap per leaf: 4194304 bytes")
        );
        assert!(text.contains("Managed task: 8 KiB; each contribution/synthesis answer: 24 KiB; generated prompt: 64 KiB"));
        assert!(text.contains("read-only work is requested, not enforced; no automatic merge"));
        assert!(text.contains("Not a sandbox or a provider-call cap; backends may delegate"));
        assert!(text.contains("No agent started; no job data created"));
        assert!(!text.contains("Model:"));
        assert!(!text.contains("Process outcome:"));
    }

    #[test]
    fn managed_results_show_workflow_and_coordinator_not_fabricated_backend_evidence() {
        let complete = managed_report("managed_completed", Some("Synthesis\nwith detail"));
        let text = render_human(&complete);
        assert!(text.contains("Status: managed workflow completed"));
        assert!(text.contains("Coordinator outcome (recorded): completed"));
        assert!(text.contains("contributor_a: completed; job job-a"));
        assert!(text.contains("Roles (recorded, not a live check)"));
        assert!(text.contains("Managed synthesis answer:\nSynthesis\nwith detail"));
        assert!(!text.contains("Model:"));
        assert!(!text.contains("Process outcome:"));
        let partial = managed_report("managed_partial", Some("partial\x1banswer"));
        let text = render_human(&partial);
        assert!(text.contains("Status: managed workflow partial"));
        assert!(text.contains("Coordinator outcome (recorded): error"));
        assert!(
            text.contains("Partial managed answer (workflow incomplete):\npartial\\u{1b}answer")
        );
        assert!(text.ends_with("Task verification: not performed."));
        assert_eq!(partial.answer.as_deref(), Some("partial\x1banswer"));
        assert!(
            render_human(&managed_report("running", None))
                .contains("recorded running (not a live process check)")
        );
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

    fn child_inspection(tracking: bool, complete: bool, rows: Vec<Value>) -> Value {
        json!({
            "contract": "coven.job-children.v1", "schema_version": 1,
            "parent_job_id": "job-parent",
            "counts": {
                "children": rows.len(), "examined_entries": 4, "record_bytes_read": 4096,
                "unknown_child_results": 0, "irrelevant_entries": 0, "nonchildren": 1,
                "legacy_entries": 0, "unsafe_or_unreadable_entries": 0,
                "unreadable_initial_records": 0, "malformed_initial_records": 0
            },
            "children": rows,
            "inspection": {"complete": complete, "tracking_available": tracking, "reasons": []},
            "coverage": "recorded_direct_children_only", "association_authenticated": false,
            "liveness": "not_checked", "task_verification": "not_performed"
        })
    }

    #[test]
    fn children_rows_show_process_results_without_live_or_team_success_claims() {
        let record = child_inspection(
            true,
            true,
            vec![
                json!({"job_id": "job-finished", "status": "process_succeeded", "exit_code": 0,
                "answer_available": true, "answer_partial": false}),
                json!({"job_id": "job-failed", "status": "not_completed", "exit_code": 2,
                "answer_available": true, "answer_partial": true}),
                json!({"job_id": "job-running", "status": "recorded_running", "exit_code": null,
                "answer_available": null, "diagnostic": "stale_unknown_liveness"}),
            ],
        );
        let original = record.clone();
        let text = render_children_human(&record);
        assert!(text.contains("Inspection: complete record scan"));
        assert!(text.contains("Projected child rows: 3"));
        assert!(text.contains("job-finished | process succeeded | 0 | available"));
        assert!(text.contains("job-failed | not completed | 2 | available (partial)"));
        assert!(
            text.contains("job-running | recorded running (not a live check) | unknown | unknown")
        );
        assert!(text.contains("registered direct child records only"));
        assert!(text.contains("Association: unauthenticated data, not authority."));
        assert!(text.contains("recorded running does not establish a live process"));
        assert!(text.ends_with("task verification is not performed."));
        assert!(!text.contains("team succeeded"));
        assert_eq!(record, original);
    }

    #[test]
    fn partial_and_legacy_inspections_keep_diagnostics_without_zero_child_claims() {
        let mut partial = child_inspection(true, false, Vec::new());
        partial["inspection"]["reasons"] = json!(["entry_limit", "unknown_child_result"]);
        let text = render_children_human(&partial);
        assert!(text.contains("Inspection: partial record scan"));
        assert!(text.contains("coverage is incomplete or unavailable"));
        assert!(text.contains("Inspection diagnostics:\n- entry_limit\n- unknown_child_result"));
        let mut legacy = child_inspection(false, false, Vec::new());
        legacy["inspection"]["reasons"] = json!(["legacy_parent"]);
        let text = render_children_human(&legacy);
        assert!(text.contains("Inspection: unavailable"));
        assert!(text.contains("Lineage tracking unavailable; child count cannot be established."));
        assert!(text.contains("legacy_parent"));
        assert!(!text.contains("Projected child rows: 0"));
        assert!(!text.contains("No registered direct child records found"));
    }

    #[test]
    fn children_renderer_sanitizes_labels_and_ignores_nonprojected_content() {
        let mut record = child_inspection(
            true,
            false,
            vec![json!({
                "job_id": "job-\x1b]52;\x07\n\u{202e}", "status": "active\x1b[2J",
                "exit_code": "untrusted-exit", "answer_available": "yes",
                "diagnostic": "bad\rrecord", "answer": "private answer text",
                "artifacts": {"answer": "/private/never-read"}, "provider_error": "secret-provider-error"
            })],
        );
        record["inspection"]["reasons"] = json!(["bad\x1brecord"]);
        record["inherited_context"] = json!("whole-environment-secret");
        let text = render_children_human(&record);
        for raw in ['\x1b', '\x07', '\r', '\u{202e}'] {
            assert!(!text.contains(raw));
        }
        assert!(text.contains(
            "job-\\u{1b}]52;\\u{7}\\n\\u{202e} | unknown | unknown | unknown | bad\\rrecord"
        ));
        assert!(text.contains("bad\\u{1b}record"));
        for ignored in [
            "active",
            "private answer text",
            "/private/never-read",
            "secret-provider-error",
            "whole-environment-secret",
        ] {
            assert!(!text.contains(ignored));
        }
    }

    #[test]
    fn lineage_warning_is_single_line_only_for_detached_or_unavailable_context() {
        assert!(render_lineage_warning(&json!({})).is_none());
        for association in ["root", "inherited"] {
            assert!(
                render_lineage_warning(&json!({"lineage": {
                    "association": association, "propagation": {"status": "ready"}
                }}))
                .is_none()
            );
        }
        let mut run = report("process_succeeded", Some("answer"));
        let original_show = render_human(&run);
        run.summary["lineage"] = json!({
            "association": "detached", "diagnostic": "cross_workspace",
            "propagation": {"status": "ready"}, "incoming_context": "private-context"
        });
        let warning = render_lineage_warning(&run.summary).unwrap();
        assert!(warning.contains("detached (cross_workspace)"));
        assert!(!warning.contains("private-context"));
        assert!(!warning.contains("unavailable"));
        assert_eq!(render_human(&run), original_show);
        run.summary["lineage"]["propagation"] =
            json!({"status": "unavailable", "diagnostic": "context_too_large"});
        let warning = render_lineage_warning(&run.summary).unwrap();
        assert_eq!(warning.matches("Lineage warning:").count(), 1);
        assert!(!warning.contains('\n'));
        assert!(warning.contains("context propagation unavailable (context_too_large)"));
        run.summary["lineage"]["association"] = json!("root");
        let warning = render_lineage_warning(&run.summary).unwrap();
        assert!(!warning.contains("detached"));
        assert!(warning.contains("unavailable"));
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
        assert_eq!(
            progress_line(Progress::ManagedRoleStarted {
                role: "contributor_a"
            }),
            "Managed role started: contributor_a\n"
        );
        assert_eq!(
            progress_line(Progress::ManagedRoleFinished {
                role: "synthesis",
                status: "completed"
            }),
            "Managed role finished: synthesis (completed)\n"
        );
        let line = progress_line(Progress::ManagedRoleFinished {
            role: "bad\x1b\nrole",
            status: "bad\rstatus",
        });
        assert!(line.len() <= PROGRESS_LIMIT);
        assert_eq!(line.matches('\n').count(), 1);
        assert!(!line.contains('\x1b'));
        assert!(!line.contains('\r'));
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
