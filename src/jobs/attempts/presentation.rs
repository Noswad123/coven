//! Terminal-safe attempt metadata, never provisioning or execution authority.
use crate::jobs::RunReport;
use serde_json::Value;
use std::path::Path;

const DISPLAY_LIMIT: usize = 2 * 1024 * 1024;
const LABEL_LIMIT: usize = 4096;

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

fn single_line(text: &str) -> String {
    let (mut text, truncated) = escaped(text, false, LABEL_LIMIT - 5);
    if truncated {
        text.push_str("[...]");
    }
    text
}

fn label(value: &Value) -> String {
    single_line(value.as_str().unwrap_or("not recorded"))
}

fn path_label(path: &Path) -> String {
    single_line(&path.to_string_lossy())
}

const POLICY: &str = "Git checkout history uses the planned committed base; source working-tree changes are not replayed as a change bundle.\nNormal configured Ygg attachments apply at apply time and may bring then-current file contents; there is no per-file frozen attachment list or attachment ban. Applicable Ygg consent, hooks and filters still apply.\nNot a sandbox: provisioning/hooks/attachments and agents may have effects. A completed review is a generated report, not acceptance, correctness or task verification.";
const RETAIN: &str = "Checkout creation/absence cannot be inferred from cancellation or workflow failure. Preserve the checkout and all retained evidence; do not automatically retry apply, remove/reset user files, or break fences. No automatic commit, merge or cleanup is performed.";

/// Body-free metadata for preview; only the new attempt's returned answer is
/// rendered otherwise. Paths are display labels and are never followed here.
pub fn render_human(report: &RunReport) -> String {
    let record = &report.summary;
    let preview = record["dry_run"].as_bool() == Some(true)
        || record["execute"].as_bool() == Some(false)
        || record["contract"] == "coven.attempt-plan.v1"
        || matches!(record["status"].as_str(), Some("preflight" | "planned"));
    let mut text = format!(
        "{}\nAttempt ID: {}\nOperation ID: {}\nSource (data): {}\nTarget checkout (data): {}\nCommitted base: {}\nNew branch: {}\nRecorded status: {}\nProvisioning outcome (recorded): {}",
        if preview {
            "Attempt preview"
        } else {
            "Attempt record (not a live status check)"
        },
        label(&record["attempt_id"]),
        label(&record["operation_id"]),
        label(&record["source_directory"]),
        label(&record["target_directory"]),
        label(&record["base_commit"]),
        label(&record["branch"]),
        label(&record["status"]),
        label(&record["provisioning"]["outcome"]),
    );
    if let Some(reason) = record["reason"].as_str() {
        text.push_str(&format!("\nReason: {}", single_line(reason)));
    }
    if let Some(bytes) = record["task"]["bytes"].as_u64() {
        text.push_str(&format!(
            "\nTask payload: {bytes} bytes; SHA-256 (data): {}",
            label(&record["task"]["sha256"])
        ));
    }
    if let Some(agent) = record["backend_preflight"]["agent"].as_str() {
        text.push_str(&format!(
            "\nSelected workflow agent: {}",
            single_line(agent)
        ));
    }
    if let Some(seconds) = record["limits"]["timeout_seconds"].as_u64() {
        text.push_str(&format!("\nAttempt timeout: {seconds}s"));
    }
    if let Some(observation) = record["inspection"]["provisioning_outcome"].as_str() {
        text.push_str(&format!(
            "\nInspection provisioning observation: {}",
            single_line(observation)
        ));
    }
    if let Some(id) = record["workflow_job"]["job_id"].as_str() {
        text.push_str(&format!(
            "\nWorkflow job association (not lineage authority): {}",
            single_line(id)
        ));
    }
    text.push_str(&format!("\n{POLICY}"));
    if preview {
        text.push_str("\nPlan: explicit Ygg provisioning followed by the existing implement-review workflow.\nDry run: no attempt allocation, checkout apply or provider dispatch. Task content and Ygg output bodies are not displayed.");
        if record["task_input"]["kind"] == "inline" {
            text.push_str("\nInline task values may be visible in argv/shell history; use --prompt-file to avoid that exposure.");
        }
        text.push_str("\nTask verification: not performed.");
        return text;
    }
    if record["provisioning"]["outcome"] == "unknown"
        || record["inspection"]["provisioning_outcome"] == "unknown"
    {
        text.push_str("\nWARNING: provisioning is uncertain. An absent, stale or historical receipt does not establish whether a checkout was created; no workflow success may be inferred.");
    }
    text.push_str(&format!("\n{RETAIN}"));
    let footer = match &report.location {
        Some(directory) => format!(
            "\n\nRetention directory: {}\nRetained attempt answer: {}\nTask verification: not performed.",
            path_label(directory),
            path_label(&directory.join("answer.txt"))
        ),
        None => "\n\nRetention directory: not recorded\nTask verification: not performed.".into(),
    };
    if let Some(answer) = report
        .answer
        .as_deref()
        .filter(|answer| !answer.trim().is_empty())
    {
        text.push_str(
            if record["status"] == "completed"
                && record["answer"]["partial"].as_bool() != Some(true)
            {
                "\n\nWorkflow/review report (not acceptance or verification):\n"
            } else {
                "\n\nPartial attempt report (not a success or checkout-absence guarantee):\n"
            },
        );
        let notice =
            "\n[Display truncated; inspect the retained answer in the retention directory below.]";
        let budget = DISPLAY_LIMIT.saturating_sub(text.len() + footer.len() + notice.len());
        let (answer, truncated) = escaped(answer, true, budget);
        text.push_str(&answer);
        if truncated {
            text.push_str(notice);
        }
    } else {
        text.push_str("\n\nNo qualified attempt answer is available in the retained data.");
    }
    text.push_str(&footer);
    text
}

fn owner_fields(record: &Value) -> String {
    let mut text = format!(
        "Attempt ID: {}\nRecorded status: {}\nOwner state: {}\nLive owner phase: {}\nEffective status: {}\nSource: {}",
        label(&record["attempt_id"]),
        label(&record["recorded_status"]),
        label(&record["owner_state"]),
        label(&record["live_owner_phase"]),
        label(&record["effective_status"]),
        label(&record["source"]),
    );
    if let Some(diagnostic) = record["diagnostic"].as_str() {
        text.push_str(&format!("\nDiagnostic: {}", single_line(diagnostic)));
    }
    if let Some(phase) = record["live_owner_detail_phase"].as_str() {
        text.push_str(&format!(
            "\nLive owner detail phase: {}",
            single_line(phase)
        ));
    }
    if let Some(diagnostic) = record["inspection"]["metadata_diagnostic"].as_str() {
        text.push_str(&format!(
            "\nMetadata diagnostic: {}",
            single_line(diagnostic)
        ));
    }
    text
}

pub fn render_status_human(record: &Value) -> String {
    format!(
        "Attempt status\n{}\n\nOwner phases describe the Coven attempt runtime, not Ygg/backend or task liveness.\n{RETAIN}\nTask verification: not performed.",
        owner_fields(record)
    )
}

pub fn render_cancel_human(record: &Value) -> String {
    let requested = match record["cancel_requested"].as_bool() {
        Some(true) => "yes",
        Some(false) => "no",
        None => "not confirmed",
    };
    format!(
        "Attempt cancellation request\nReceipt outcome: {}\nCancel requested: {requested}\n{}\n\nA receipt is not confirmed process termination or remote cancellation.\n{RETAIN}\nTask verification: not performed.",
        label(&record["outcome"]),
        owner_fields(record)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn report(status: &str, provisioning: &str, answer: Option<&str>) -> RunReport {
        RunReport {
            cli_exit_code: if status == "completed" { 0 } else { 1 },
            summary: json!({"contract":"coven.attempt.v1","schema_version":1,
                "attempt_id":"attempt-example","operation_id":"operation-example",
                "source_directory":"/source","target_directory":"/checkout",
                "base_commit":"a".repeat(40),"branch":"new-branch","status":status,
                "provisioning":{"outcome":provisioning}, "workflow_job":{"job_id":"job-workflow"},
                "answer":{"partial":status != "completed"}, "task_verification":"not_performed"}),
            answer: answer.map(str::to_owned),
            location: Some(PathBuf::from("/data/attempts/attempt-example")),
        }
    }

    #[test]
    fn preview_discloses_normal_apply_time_attachments_without_exposing_bodies() {
        let mut report = report("preflight", "not_started", Some("PRIVATE_TASK_OR_ANSWER"));
        report.summary["ygg_preview"] = json!({"body":"PRIVATE_YGG_OUTPUT"});
        report.summary["task_input"] = json!({"kind":"inline"});
        let text = render_human(&report);
        assert!(text.contains("Normal configured Ygg attachments apply at apply time"));
        assert!(text.contains("no per-file frozen attachment list or attachment ban"));
        assert!(text.contains("then-current file contents"));
        assert!(text.contains("no attempt allocation, checkout apply or provider dispatch"));
        assert!(!text.contains("PRIVATE_TASK_OR_ANSWER"));
        assert!(!text.contains("PRIVATE_YGG_OUTPUT"));
        assert!(text.contains("argv/shell history"));
        assert!(!text.ends_with('\n'));
    }

    #[test]
    fn unknown_receipt_and_cancellation_never_imply_checkout_absence_or_safe_retry() {
        for status in ["partial", "cancelled", "timed_out", "preparing"] {
            let report = report(status, "unknown", Some("available evidence\n"));
            let original = report.summary.clone();
            let text = render_human(&report);
            assert!(text.contains("WARNING: provisioning is uncertain"));
            assert!(text.contains("stale or historical receipt"));
            assert!(text.contains("do not automatically retry apply"));
            assert!(text.contains("Partial attempt report"));
            assert!(text.contains("Retention directory: /data/attempts/attempt-example"));
            assert!(!text.contains("Retention directory: /checkout"));
            assert_eq!(report.summary, original);
        }
        let mut retained = report("preparing", "not_started", None);
        retained.summary["inspection"] = json!({"effective_status":"owner_readiness_unconfirmed", "provisioning_outcome":"unknown"});
        let text = render_human(&retained);
        assert!(text.contains("Provisioning outcome (recorded): not_started"));
        assert!(text.contains("Inspection provisioning observation: unknown"));
        assert!(text.contains("WARNING: provisioning is uncertain"));
    }

    #[test]
    fn completed_workflow_report_is_not_task_acceptance_or_verification() {
        let report = report(
            "completed",
            "succeeded",
            Some("BLOCKER: change is incorrect.\n\tFix needed."),
        );
        let text = render_human(&report);
        assert!(text.contains("Workflow/review report (not acceptance or verification)"));
        assert!(text.contains("BLOCKER: change is incorrect.\n\tFix needed."));
        assert!(text.contains("Workflow job association (not lineage authority): job-workflow"));
        assert!(text.ends_with("Task verification: not performed."));
        assert!(!text.contains("Model:"));
    }

    #[test]
    fn labels_and_report_escape_terminal_controls_without_changing_retained_data() {
        let raw = "answer\n\tline\r\x1b]52;secret\x07\u{202e}\u{85}\u{2028}\u{2029}";
        let mut report = report("partial", "unknown", Some(raw));
        report.summary["target_directory"] = json!("/target\n\x1b\u{202e}");
        let original = report.summary.clone();
        let text = render_human(&report);
        assert!(text.contains("answer\n\tline\\r\\u{1b}]52;secret"));
        assert!(text.contains("/target\\n\\u{1b}\\u{202e}"));
        for bad in [
            '\x1b', '\r', '\x07', '\u{202e}', '\u{85}', '\u{2028}', '\u{2029}',
        ] {
            assert!(!text.contains(bad));
        }
        assert_eq!(report.answer.as_deref(), Some(raw));
        assert_eq!(report.summary, original);
    }

    #[test]
    fn display_limit_uses_whole_utf8_scalars_and_preserves_raw_answer() {
        let raw = format!("{}{}", "\u{e9}".repeat(600000), "\x1b".repeat(600000));
        let report = report("completed", "succeeded", Some(&raw));
        let text = render_human(&report);
        assert!(text.len() <= DISPLAY_LIMIT);
        assert!(text.contains("Display truncated"));
        assert!(text.contains("/data/attempts/attempt-example/answer.txt"));
        assert_eq!(report.answer.as_deref(), Some(raw.as_str()));
        assert_eq!(
            escaped("\u{e9}\u{e9}", true, 3),
            ("\u{e9}".to_owned(), true)
        );
    }

    #[test]
    fn status_and_cancel_present_runtime_receipts_not_checkout_cleanup_or_backend_stop() {
        for outcome in [
            "requested",
            "already_requested",
            "already_stopping",
            "already_finishing",
            "already_recorded_terminal",
            "owner_unconfirmed",
        ] {
            let view = json!({"attempt_id":"attempt-example","recorded_status":"preparing",
                "live_owner_phase":"running","live_owner_detail_phase":"provisioning","owner_state":"confirmed","effective_status":"running",
                "source":"live_owner","outcome":outcome,"cancel_requested":outcome == "requested",
                "termination_confirmed":false,"remote_cancellation_confirmed":false,"private_ygg_output":"PRIVATE"});
            let cancel = render_cancel_human(&view);
            assert!(cancel.contains(&format!("Receipt outcome: {outcome}")));
            assert!(cancel.contains("not confirmed process termination or remote cancellation"));
            assert!(cancel.contains("Checkout creation/absence cannot be inferred"));
            assert!(!cancel.contains("PRIVATE"));
            let status = render_status_human(&view);
            assert!(status.contains("Live owner phase: running"));
            assert!(status.contains("Live owner detail phase: provisioning"));
            assert!(status.contains("not Ygg/backend or task liveness"));
        }
    }
}
