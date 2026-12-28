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

fn input_context_note(record: &Value) -> String {
    let Some(context) = record
        .get("input_context")
        .filter(|value| value.is_object())
    else {
        return String::new();
    };
    let bytes = context["source_answer_bytes"]
        .as_u64()
        .map(|n| n.to_string())
        .unwrap_or_else(|| "unknown".into());
    let mut text = format!(
        "\nSaved input: {}; recorded status: {}; source answer: {bytes} bytes (untrusted data, not a resume or execution parent).\nCaptured answer SHA-256: {}",
        label(&context["source_job_id"]),
        label(&context["source_recorded_status"]),
        label(&context["source_answer_sha256"]),
    );
    if context["source_partial"].as_bool() == Some(true)
        || !matches!(
            context["source_recorded_status"].as_str(),
            Some("process_succeeded" | "managed_completed")
        )
    {
        text.push_str(
            "\nWarning: saved input is partial or from a non-successful source and is unverified.",
        );
    }
    text
}

fn inline_privacy_note(record: &Value) -> &'static str {
    if record["task_input"]["kind"].as_str() == Some("inline") {
        "\nInline input may be visible in process arguments and shell history; use --prompt-file to avoid that exposure."
    } else {
        ""
    }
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
        "\n\nRetained answer: {answer}\nJob directory: {directory}{}\nTask verification: not performed.",
        input_context_note(&report.summary)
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
        let context = input_context_note(record);
        let inline_privacy = inline_privacy_note(record);
        return format!(
            "Dry run: {agent}\nExecutable: {}\nWorkspace: {workspace}\nPrompt: {} bytes{context}{inline_privacy}\nLimits: {}s timeout; {} bytes captured output\nNo agent started; no job data created.\nNot a sandbox: a real run may use paid providers, network and credentials, and modify files.\nTask verification: not performed.",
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
    let implement_review = record["workflow"]["kind"].as_str() == Some("implement_review_v1");
    let review_only = record["workflow"]["kind"].as_str() == Some("review_changes_v1");
    let review_report = implement_review || review_only;
    let unsupported = record["workflow"].get("kind").is_some()
        && !matches!(
            record["workflow"]["kind"].as_str(),
            Some("implement_review_v1" | "review_changes_v1" | "two_contributors_synthesis_v1")
        );
    let seconds = record["limits"]["timeout_seconds"]
        .as_u64()
        .map(|n| n.to_string())
        .unwrap_or_else(|| "not recorded".into());
    let bytes = record["limits"]["max_output_bytes"]
        .as_u64()
        .map(|n| n.to_string())
        .unwrap_or_else(|| "not recorded".into());
    let limits = if review_only {
        format!(
            "Whole-run deadline: {seconds}s; captured output cap per leaf: {bytes} bytes.\nAssembled task: 8 KiB; reviewer report: 24 KiB; generated prompt: 64 KiB.\nExisting change bundle including manifest: 24 KiB total, at most 32 paths."
        )
    } else if implement_review {
        format!(
            "Whole-run deadline: {seconds}s; captured output cap per leaf: {bytes} bytes.\nAssembled task: 8 KiB; each implementer/reviewer report: 24 KiB; generated prompt: 64 KiB.\nActual change bundle including manifest: 24 KiB total, at most 32 paths."
        )
    } else {
        format!(
            "Whole-run deadline: {seconds}s; captured output cap per leaf: {bytes} bytes.\nManaged task: 8 KiB; each contribution/synthesis answer: 24 KiB; generated prompt: 64 KiB.",
        )
    };
    let caution = if review_only {
        "No implementer is run. Reviewer read-only work is requested, not enforced; this is not a sandbox.\nIgnored, outside-workspace and transient changes are not covered. No automatic fixes, retries, acceptance, commits, merge or push; later drift is reported without attribution or reset."
    } else if implement_review {
        "Implementation may change the shared workspace. Reviewer read-only work is requested, not enforced; this is not a sandbox.\nNo automatic fixes, retries, commits, merge or push; direct-job limits are not provider-call caps."
    } else {
        "Shared workspace: read-only work is requested, not enforced; no automatic merge.\nNot a sandbox or a provider-call cap; backends may delegate."
    };
    if record["status"].as_str() == Some("preflight") {
        let context = input_context_note(record);
        let inline_privacy = inline_privacy_note(record);
        let plan = if unsupported {
            "Unsupported workflow kind; no execution plan can be inferred from this metadata."
        } else if review_only {
            "One fresh reviewer of the full existing staged/unstaged/nonignored untracked capture; at most 1 direct agent job.\nRequires existing dirty changes at the canonical Git toplevel with an existing HEAD, a supported nonsparse/non-unmerged index without submodules or filters, and a job store outside the repository.\nCapture is prepared read-only before allocation, including dry-run; no supported changes is refused. Reviewer receives original task and workspace changes, not an implementation report.\nReview completion means a report was generated, not acceptance or correctness."
        } else if implement_review {
            "Implementer, then automatic fresh review; up to 2 direct agent jobs, serial.\nRequires a clean Git toplevel with existing HEAD; nonignored untracked dirt, sparse/unmerged state and submodules are unsupported; job store must be outside the repository.\nActual captured staged/unstaged/untracked changes plus manifest: 24 KiB total, at most 32 paths. Reviewer receives that capture and the implementer report, not a resumed session.\nReview completion means a report was generated, not acceptance or correctness."
        } else {
            "2 parallel contributors, then 1 synthesis; up to 3 direct agent jobs."
        };
        return format!(
            "Managed run dry run\nWorkspace: {}\nSelected agent: {}\nPlan: {plan}\n{limits}{context}{inline_privacy}\n{caution}\nNo agent started; no job data created.\nTask verification: not performed.",
            label(&record["workspace"]),
            label(&record["agent"]),
        );
    }
    let status = match record["status"].as_str() {
        _ if unsupported => "unsupported managed workflow kind (record data only)",
        Some("managed_completed") if review_report => "review completed; not accepted or verified",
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
        text.push_str(if review_report {
            "\nRoles (recorded process/report checks, not acceptance or verification):"
        } else {
            "\nRoles (recorded, not a live check):"
        });
        for role in roles.iter().take(if review_only {
            1
        } else if implement_review {
            2
        } else {
            3
        }) {
            let role_status = if review_report && role["status"] == "accepted" {
                "report captured (process/data checks only)".to_owned()
            } else {
                label(&role["status"])
            };
            text.push_str(&format!(
                "\n- {}: {}; job {}",
                label(&role["role"]),
                role_status,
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
                if unsupported {
                    "\n\nRecorded answer (unsupported workflow kind):\n"
                } else if review_report {
                    "\n\nReview report (not acceptance or verification):\n"
                } else {
                    "\n\nManaged synthesis answer:\n"
                }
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
                Some("managed_completed")
                    if matches!(
                        row["workflow"]["kind"].as_str(),
                        Some("implement_review_v1" | "review_changes_v1")
                    ) =>
                {
                    "review completed; not accepted or verified"
                }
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
    let owner_column = record["jobs"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|row| row.get("owner").is_some()));
    if let Some(rows) = record["jobs"].as_array().filter(|rows| !rows.is_empty()) {
        text.push_str("\n\nID | Recorded status | Created (unix s) | Duration | Agent | Model | Workspace (data) | Parent | Diagnostic");
        if owner_column {
            text.push_str(" | Owner (Coven runtime)");
        }
        for row in rows.iter().take(256) {
            let status = match row["status"].as_str() {
                Some("recorded_running") => "recorded running (not live)",
                Some("process_succeeded") => "process succeeded",
                Some("not_completed") => "not completed",
                Some("managed_completed")
                    if matches!(
                        row["workflow_kind"].as_str(),
                        Some("implement_review_v1" | "review_changes_v1")
                    ) =>
                {
                    "review completed; not accepted or verified"
                }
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
            if owner_column {
                let owner = &row["owner"];
                text.push_str(&format!(
                    " | {}",
                    inline(owner["owner_state"].as_str().unwrap_or("not checked"), 256)
                ));
                if let Some(phase) = owner["live_owner_phase"].as_str() {
                    text.push_str(&format!(": {}", inline(phase, 256)));
                }
                if let Some(effective) = row["effective_status"].as_str() {
                    text.push_str(&format!("; effective: {}", inline(effective, 256)));
                }
                if let Some(reason) = owner["reason"].as_str() {
                    text.push_str(&format!(" ({})", inline(reason, 256)));
                }
            }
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
    if owner_column {
        text.push_str(
            "\nOwner observations concern the Coven runtime, not backend or task liveness.",
        );
    }
    text
}

fn owner_record_fields(record: &Value) -> String {
    let mut text = format!(
        "Job ID: {}\nRecorded status: {}\nOwner state: {}\nLive owner phase: {}\nEffective status: {}\nSource: {}",
        label(&record["job_id"]),
        label(&record["recorded_status"]),
        label(&record["owner_state"]),
        label(&record["live_owner_phase"]),
        label(&record["effective_status"]),
        label(&record["source"]),
    );
    if let Some(diagnostic) = record["diagnostic"].as_str() {
        text.push_str(&format!("\nDiagnostic: {}", inline(diagnostic, 256)));
    }
    if let Some(diagnostic) = record["inspection"]["metadata_diagnostic"].as_str() {
        text.push_str(&format!(
            "\nMetadata diagnostic: {}",
            inline(diagnostic, 256)
        ));
    }
    text
}

pub fn render_status_human(record: &Value) -> String {
    format!(
        "Job status\n{}\n\nOwner observations concern the Coven runtime, not backend or task liveness.\nTask verification: not performed.",
        owner_record_fields(record)
    )
}

pub fn render_cancel_human(record: &Value) -> String {
    let requested = match record["cancel_requested"].as_bool() {
        Some(true) => "yes",
        Some(false) => "no",
        None => "not confirmed",
    };
    format!(
        "Job cancel request\nReceipt outcome: {}\nCancel requested: {requested}\n{}\n\nA request receipt does not confirm process termination.\nRemote cancellation and backend/server quiescence are not confirmed.\nOwner observations concern the Coven runtime, not backend or task liveness.\nTask verification: not performed.",
        label(&record["outcome"]),
        owner_record_fields(record),
    )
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

/// Removal metadata only: paths, relations and terminal status are never authority
/// to follow a serialized path, signal a process, or remove associated data.
pub fn render_removal_human(report: &Value) -> String {
    let preview = report["outcome"] == "preview" && report["apply"].as_bool() == Some(false);
    let eligible = report["eligible"].as_bool() == Some(true);
    let needs_review = report["outcome"] == "needs_review" || report["phase"] == "needs_review";
    let heading = match report["outcome"].as_str() {
        _ if needs_review => "Removal needs review; no automatic alias unlink",
        Some("preview") if preview && eligible => "Would remove (preview only; nonbinding)",
        Some("preview") => "Removal preview (not eligible or unconfirmed)",
        Some("refused") => "Removal refused",
        Some("removed") => "Removed selected job artifacts",
        Some("already_removed") => "Already removed (completed removal journal)",
        Some("partial") => "Removal pending/partial",
        _ => "Removal outcome unknown; inspect retained evidence",
    };
    let number = |value: &Value| {
        value
            .as_u64()
            .map(|n| n.to_string())
            .unwrap_or_else(|| "unknown".into())
    };
    let mut text = format!(
        "{heading}\nJob ID: {}\nSelected location (data): {}\nRecorded job status (data): {}\nRemoval phase: {}\nSelected counts: {} objects; {} files; {} logical bytes.\nCoverage: {}; examined jobs: {}; attempts: {}; migration journals: {}.\nProgress: {} objects unlinked.",
        label(&report["job_id"]),
        label(&report["selected"]["location"]),
        label(&report["selected"]["recorded_status"]),
        label(&report["phase"]),
        number(&report["selected"]["objects"]),
        number(&report["selected"]["files"]),
        number(&report["selected"]["logical_bytes"]),
        match report["coverage"]["complete"].as_bool() {
            Some(true) => "complete bounded scan",
            Some(false) => "incomplete",
            None => "unknown",
        },
        number(&report["coverage"]["examined_jobs"]),
        number(&report["coverage"]["examined_attempts"]),
        number(&report["coverage"]["examined_journals"]),
        number(&report["progress"]["unlinked_objects"]),
    );
    let migration = &report["migration"];
    if migration["referenced"].as_bool() == Some(true) {
        text.push_str("\n\nMigration association reported: only verified known legacy alias entry unlinks may be included. Aliases are not followed to remove target files or source-workspace contents.");
    } else {
        text.push_str("\n\nMigration association: no reference reported.");
    }
    text.push_str(&format!(
        "\nMigration alias entries unlinked (separate from selected job-data counts): {}",
        migration["aliases_unlinked"]
            .as_u64()
            .map(|n| n.to_string())
            .unwrap_or_else(|| if report.get("migration").is_none() {
                "0".into()
            } else {
                "unknown".into()
            })
    ));
    if let Some(aliases) = migration["aliases"]
        .as_array()
        .filter(|aliases| !aliases.is_empty())
    {
        text.push_str("\nLegacy alias entry location (data) | Reported status");
        for alias in aliases {
            text.push_str(&format!(
                "\n{} | {}",
                label(&alias["location"]),
                label(&alias["status"])
            ));
        }
    }
    if let Some(reason) = report["reason"].as_str() {
        text.push_str(&format!("\nReason: {}", inline(reason, INLINE_LIMIT)));
    }
    for (field, title) in [
        ("refusal_reasons", "Refusal reasons"),
        ("warnings", "Warnings"),
    ] {
        if let Some(values) = report[field].as_array().filter(|v| !v.is_empty()) {
            text.push_str(&format!("\n\n{title}:"));
            for value in values {
                text.push_str(&format!(
                    "\n- {}",
                    inline(
                        value.as_str().unwrap_or("unavailable metadata"),
                        INLINE_LIMIT
                    )
                ));
            }
        }
    }
    text.push_str("\n\nRelated records retained (no cascade):");
    for (field, title) in [
        ("parent_ids", "Parents"),
        ("child_ids", "Children"),
        ("context_consumer_ids", "Saved-context consumers"),
        ("attempt_ids", "Attempts"),
    ] {
        if let Some(ids) = report["relations"][field].as_array() {
            text.push_str(&format!("\n{title}: {}", ids.len()));
            for id in ids {
                text.push_str(&format!(
                    "\n- {}",
                    inline(id.as_str().unwrap_or("unavailable ID"), 256)
                ));
            }
        } else {
            text.push_str(&format!("\n{title}: unknown"));
        }
    }
    if preview {
        text.push_str("\n\nPreview is read-only and nonbinding; apply must revalidate safety and identity. No removal has been applied by this preview.");
        if eligible && !needs_review {
            text.push_str("\nAction: rerun this same central-ID-only command WITHOUT --dry-run to remove the selected job after reviewing this nonbinding preview.");
        }
    }
    if report["outcome"] == "partial" && !needs_review {
        text.push_str("\n\nThe job may already be retired from normal lookup while data remains retained until validated purge/resume. Preserve the transaction and remaining data; do not replace the directory or automatically roll back. Only an explicit rerun of this same central ID WITHOUT --dry-run can resume the same known safe operation after identity/safety revalidation; there is no automatic retry.");
    }
    if needs_review {
        text.push_str("\n\nA reappearing or changed alias after completed removal requires review, not automatic unlink or a force/bypass rerun. Preserve the entry and audit evidence for inspection.");
    }
    let footer = "\n\nScope: selected central job data plus only verified known associated legacy alias entries. The central job is retired first; validated alias entries are unlinked before job-data purge. No alias is followed to delete its target; only the separately retired selected job data is purged. Source-workspace files, legacy directories, unrelated aliases/jobs, attempts, independent context snapshots and shared migration journals are retained. Journal locators and recorded paths are data, not arbitrary deletion authority; terminal references are not permission to signal stored PIDs or delete worktrees.\nActive/unconfirmed owners or socket entries (even stale), unsettled/conflicting migration evidence and incomplete/malformed scans are refused. Completed consistent migration evidence may qualify with verified associated alias entries; not all migrations are supported. There is no force, cascade or automatic cancellation.\nSelected counts and progress cover job data only; alias-entry unlinks are separate. Logical byte counts do not guarantee reclaimed disk space or secure erasure. Permanent removal/migration audit metadata may retain IDs, inodes, counts and historical paths.";
    let notice = "\n[Human display truncated; use --json for the bounded removal metadata report.]";
    let budget = DISPLAY_LIMIT.saturating_sub(footer.len() + notice.len());
    if text.len() > budget {
        let mut end = budget;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str(notice);
    }
    text.push_str(footer);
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

    fn removal_report(outcome: &str, apply: bool, eligible: bool) -> Value {
        json!({"contract":"coven.job-removal.v1","job_id":"job-target","outcome":outcome,
            "apply":apply,"eligible":eligible,"reason":null,"refusal_reasons":[],"phase":"inspected",
            "selected":{"location":"/data/coven/jobs/job-target","recorded_status":"process_succeeded",
                "objects":7,"files":5,"logical_bytes":8192},
            "relations":{"parent_ids":["job-parent"],"child_ids":["job-child"],
                "context_consumer_ids":["job-context-copy"],"attempt_ids":["attempt-related"]},
            "coverage":{"complete":true,"examined_jobs":4,"examined_attempts":1,"examined_journals":0},
            "progress":{"unlinked_objects":0},"warnings":[],
            "cli_exit_code":if matches!(outcome,"removed"|"already_removed") || (outcome=="preview"&&eligible) {0}else{1}})
    }

    #[test]
    fn removal_preview_is_nonbinding_and_drop_dry_run_action_requires_eligible_preview() {
        let preview = removal_report("preview", false, true);
        let original = preview.clone();
        let text = render_removal_human(&preview);
        assert!(text.contains("Would remove (preview only; nonbinding)"));
        assert!(text.contains("Preview is read-only and nonbinding"));
        assert!(text.contains("Action: rerun this same central-ID-only command WITHOUT --dry-run"));
        assert!(!text.contains("--apply"));
        assert!(text.contains("7 objects; 5 files; 8192 logical bytes"));
        assert!(text.contains("Related records retained (no cascade)"));
        assert!(text.contains("job-child"));
        assert!(text.contains("job-context-copy"));
        assert!(text.contains("attempt-related"));
        assert!(text.contains("not permission to signal stored PIDs or delete worktrees"));
        assert_eq!(preview, original);
        for outcome in ["refused", "removed", "already_removed", "partial"] {
            assert!(
                !render_removal_human(&removal_report(outcome, true, true)).contains("Action:")
            );
        }
        assert!(
            !render_removal_human(&removal_report("preview", false, false))
                .contains("WITHOUT --dry-run")
        );
    }

    #[test]
    fn migrated_removal_preview_and_completion_show_entry_scope_and_separate_alias_counts() {
        let mut preview = removal_report("preview", false, true);
        preview["migration"] = json!({"referenced":true,"aliases_unlinked":0,"aliases":[
            {"location":"/old/workspace/.coven/jobs/job-target","status":"pending"},
            {"location":"/other/workspace/.coven/jobs/job-target","status":"absent"}]});
        let original = preview.clone();
        let text = render_removal_human(&preview);
        assert!(text.contains("/old/workspace/.coven/jobs/job-target | pending"));
        assert!(text.contains("/other/workspace/.coven/jobs/job-target | absent"));
        assert!(text.contains(
            "Migration alias entries unlinked (separate from selected job-data counts): 0"
        ));
        assert!(text.contains("7 objects; 5 files; 8192 logical bytes"));
        assert!(text.contains("Progress: 0 objects unlinked"));
        assert!(text.contains("WITHOUT --dry-run"));
        assert!(text.contains("No alias is followed to delete its target"));
        assert!(!text.contains("migrated-history associations"));
        assert_eq!(preview, original);
        preview["outcome"] = json!("removed");
        preview["apply"] = json!(true);
        preview["migration"]["aliases"][0]["status"] = json!("unlinked");
        preview["migration"]["aliases_unlinked"] = json!(1);
        preview["progress"]["unlinked_objects"] = json!(7);
        let text = render_removal_human(&preview);
        assert!(text.contains("Progress: 7 objects unlinked"));
        assert!(!text.contains("Progress: 8 objects unlinked"));
        assert!(text.contains("separate from selected job-data counts): 1"));
        assert!(text.contains("| unlinked"));
        assert!(text.contains("shared migration journals are retained"));
        assert!(text.contains("historical paths"));
        assert!(!text.contains("Action:"));
    }

    #[test]
    fn migrated_partial_and_conflicting_aliases_are_escaped_without_deletion_authority() {
        let mut report = removal_report("partial", true, false);
        report["phase"] = json!("aliases_pending");
        report["migration"] = json!({"referenced":true,"aliases_unlinked":0,"aliases":[
            {"location":"/old\n\x1b\u{202e}/job-target","status":"conflict\r\u{85}",
                "target":"PRIVATE_TARGET_NOT_DISPLAYED","body":"PRIVATE_SOURCE_BODY"}]});
        let original = report.clone();
        let text = render_removal_human(&report);
        assert!(text.contains("/old\\n\\u{1b}\\u{202e}/job-target | conflict\\r\\u{85}"));
        assert!(text.contains("data remains retained until validated purge/resume"));
        assert!(text.contains("same central ID WITHOUT --dry-run"));
        assert!(!text.contains("PRIVATE_TARGET_NOT_DISPLAYED"));
        assert!(!text.contains("PRIVATE_SOURCE_BODY"));
        for bad in ['\x1b', '\r', '\u{202e}', '\u{85}'] {
            assert!(!text.contains(bad));
        }
        assert_eq!(report, original);
        report["outcome"] = json!("refused");
        let text = render_removal_human(&report);
        assert!(!text.contains("Action:"));
        assert!(!text.contains("WITHOUT --dry-run"));
    }

    #[test]
    fn reappearing_completed_alias_needs_review_not_automatic_unlink_or_resume() {
        for outcome in ["needs_review", "already_removed", "partial"] {
            let mut report = removal_report(outcome, true, false);
            report["phase"] = json!("needs_review");
            report["migration"] = json!({"referenced":true,"aliases_unlinked":1,"aliases":[
                {"location":"/old/.coven/jobs/job-target","status":"reappeared_after_completion"}]});
            let text = render_removal_human(&report);
            assert!(text.starts_with("Removal needs review; no automatic alias unlink"));
            assert!(text.contains("requires review, not automatic unlink"));
            assert!(!text.contains("Action:"));
            assert!(!text.contains("WITHOUT --dry-run"));
        }
    }

    #[test]
    fn ordinary_legacy_removal_report_defaults_to_no_migration_reference_without_recounting_data() {
        let mut report = removal_report("removed", true, true);
        report["progress"]["unlinked_objects"] = json!(7);
        let text = render_removal_human(&report);
        assert!(text.contains("Migration association: no reference reported"));
        assert!(text.contains("separate from selected job-data counts): 0"));
        assert!(text.contains("7 objects; 5 files; 8192 logical bytes"));
        assert!(text.contains("Progress: 7 objects unlinked"));
        assert!(!text.contains("Legacy alias entry location"));
    }

    #[test]
    fn removal_refusals_and_completed_journals_are_not_process_success_or_cleanup_permission() {
        let mut refused = removal_report("refused", false, false);
        refused["coverage"]["complete"] = json!(false);
        refused["refusal_reasons"] = json!([
            "owner_unconfirmed",
            "socket_entry_present",
            "migration_associated",
            "scan_incomplete"
        ]);
        let text = render_removal_human(&refused);
        assert!(text.contains("Removal refused"));
        assert!(text.contains("Coverage: incomplete"));
        assert!(text.contains("owner_unconfirmed"));
        assert!(text.contains("migration_associated"));
        assert!(!text.contains("--apply"));
        assert!(!text.contains("WITHOUT --dry-run"));
        assert!(
            render_removal_human(&removal_report("removed", true, true))
                .starts_with("Removed selected job artifacts")
        );
        let completed = render_removal_human(&removal_report("already_removed", true, true));
        assert!(completed.starts_with("Already removed (completed removal journal)"));
        assert!(completed.contains("do not guarantee reclaimed disk space or secure erasure"));
        assert!(!completed.contains("process succeeded"));
    }

    #[test]
    fn partial_removal_retains_transaction_data_and_escapes_untrusted_metadata() {
        let mut report = removal_report("partial", true, false);
        report["phase"] = json!("retired");
        report["progress"]["unlinked_objects"] = json!(2);
        report["selected"]["location"] = json!("/data/\x1b]52;\x07\n\u{202e}");
        report["reason"] = json!("interrupted\r\u{85}");
        report["warnings"] = json!(["preserve\u{2028}remaining\u{2029}data"]);
        report["answer"] = json!("PRIVATE_ARTIFACT_BODY");
        report["control"] = json!({"pid":123,"instance_id":"PRIVATE_CONTROL"});
        let original = report.clone();
        let text = render_removal_human(&report);
        assert!(text.starts_with("Removal pending/partial"));
        assert!(text.contains("retired from normal lookup while data remains retained"));
        assert!(text.contains("same known safe operation"));
        assert!(text.contains("same central ID WITHOUT --dry-run"));
        assert!(!text.contains("--apply"));
        assert!(text.contains("Progress: 2 objects unlinked"));
        assert!(text.contains("/data/\\u{1b}]52;\\u{7}\\n\\u{202e}"));
        for bad in [
            '\x1b', '\x07', '\r', '\u{202e}', '\u{85}', '\u{2028}', '\u{2029}',
        ] {
            assert!(!text.contains(bad));
        }
        assert!(!text.contains("PRIVATE_ARTIFACT_BODY"));
        assert!(!text.contains("PRIVATE_CONTROL"));
        assert!(!text.contains("Action:"));
        assert_eq!(report, original);
        assert!(!text.ends_with('\n'));
    }

    #[test]
    fn removal_display_cap_preserves_safety_footer_and_metadata_without_raw_escapes() {
        let mut report = removal_report("refused", false, false);
        report["warnings"] = json!(vec!["\u{202e}".repeat(200); 1500]);
        assert!(serde_json::to_vec(&report).unwrap().len() <= 1024 * 1024);
        let original = report.clone();
        let text = render_removal_human(&report);
        assert!(text.len() <= DISPLAY_LIMIT);
        assert!(text.contains("Human display truncated"));
        assert!(text.contains("no force, cascade or automatic cancellation"));
        assert!(text.contains("secure erasure"));
        assert!(!text.contains('\u{202e}'));
        assert_eq!(report, original);
    }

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
    fn owner_column_is_separate_from_recorded_status_and_backend_liveness() {
        let record = json!({"root":"/jobs", "observed_total":2, "has_more":false,
        "coverage":{"complete":true}, "inspection":{"suggested_exit_code":0},
        "jobs":[
            {"id":"job-a", "status":"recorded_running", "recorded_status":"running",
                "effective_status":"running", "owner":{"owner_state":"confirmed", "live_owner_phase":"running"}},
            {"id":"job-b", "status":"recorded_running", "recorded_status":"running",
                "effective_status":"interrupted_or_unknown", "owner":{"owner_state":"not_probed", "reason":"budget"}}
        ]});
        let original = record.clone();
        let text = render_list_human(&record);
        assert!(text.contains("Owner (Coven runtime)"));
        assert_eq!(text.matches("recorded running (not live)").count(), 2);
        assert!(text.contains("confirmed: running; effective: running"));
        assert!(text.contains("not_probed; effective: interrupted_or_unknown (budget)"));
        assert!(text.contains("not backend or task liveness"));
        assert_eq!(record, original);
    }

    #[test]
    fn status_distinguishes_stale_metadata_from_confirmed_runtime_phase() {
        let mut record = json!({"contract":"coven.job-status.v1", "job_id":"job-a",
            "recorded_status":"running", "live_owner_phase":null,
            "effective_status":"interrupted_or_unknown", "source":"recorded_metadata",
            "owner_state":"unconfirmed", "diagnostic":"job_control_unconfirmed",
            "inspection":{"suggested_exit_code":1}, "provider_error":"private-provider-error",
            "answer":"private-answer", "pid":123});
        let text = render_status_human(&record);
        assert!(text.contains("Recorded status: running"));
        assert!(text.contains("Owner state: unconfirmed"));
        assert!(text.contains("Effective status: interrupted_or_unknown"));
        assert!(!text.contains("private-provider-error"));
        assert!(!text.contains("private-answer"));
        assert!(!text.contains("123"));
        assert!(!text.contains("dead"));
        record["owner_state"] = json!("confirmed");
        record["live_owner_phase"] = json!("finalizing");
        record["effective_status"] = json!("finalizing");
        record["source"] = json!("live_owner");
        record["diagnostic"] = json!("bad\x1b\r\u{202e}record");
        let original = record.clone();
        let text = render_status_human(&record);
        assert!(text.contains("Live owner phase: finalizing"));
        assert!(text.contains("bad\\u{1b}\\r\\u{202e}record"));
        assert!(!text.contains('\x1b'));
        assert!(text.ends_with("Task verification: not performed."));
        assert_eq!(record, original);
    }

    #[test]
    fn cancel_receipts_never_claim_confirmed_termination_or_remote_cancellation() {
        for outcome in [
            "requested",
            "already_requested",
            "already_stopping",
            "already_finishing",
            "already_recorded_terminal",
            "owner_unconfirmed",
        ] {
            let record = json!({"contract":"coven.job-cancel.v1", "job_id":"job-a", "outcome":outcome,
                "cancel_requested":matches!(outcome, "requested" | "already_requested"),
                "termination_confirmed":false, "remote_cancellation_confirmed":false,
                "recorded_status":"running", "owner_state":"unconfirmed",
                "effective_status":"interrupted_or_unknown"});
            let text = render_cancel_human(&record);
            assert!(text.contains(&format!("Receipt outcome: {outcome}")));
            assert!(text.contains("does not confirm process termination"));
            assert!(
                text.contains(
                    "Remote cancellation and backend/server quiescence are not confirmed"
                )
            );
            assert!(!text.contains("successfully cancelled"));
            assert!(!text.ends_with('\n'));
        }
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

    #[test]
    fn inline_preview_explains_argv_privacy_without_body_or_normal_output_changes() {
        for mut report in [report("preflight", None), managed_report("preflight", None)] {
            report.summary["task_input"] = json!({"kind":"inline", "command_line_visible":true});
            let text = render_human(&report);
            assert!(
                text.contains("Inline input may be visible in process arguments and shell history")
            );
            assert!(text.contains("use --prompt-file to avoid that exposure"));
            assert!(text.contains("No agent started; no job data created"));
            assert!(report.summary["task_input"].get("text").is_none());
        }
        let mut completed = report("process_succeeded", Some("actual answer\n"));
        let before = render_human(&completed);
        completed.summary["task_input"] = json!({"kind":"inline", "command_line_visible":true});
        assert_eq!(render_human(&completed), before);
    }

    #[test]
    fn context_preview_and_results_show_only_sanitized_metadata_not_source_bodies() {
        let metadata = json!({
            "contract":"coven.job-input-context.v1", "source_job_id":"job-source\x1b\u{202e}",
            "source_recorded_status":"not_completed", "source_partial":true,
            "source_answer_bytes":13000, "trust":"untrusted_saved_answer",
            "source_answer_sha256":"a".repeat(64),
            "source_answer":"PRIVATE_SOURCE_BODY", "control":{"instance_id":"PRIVATE_SOURCE_CONTROL"}
        });
        for mut report in [
            report("preflight", None),
            managed_report("preflight", None),
            report("process_succeeded", Some("NEW_ANSWER_ONLY")),
            managed_report("managed_completed", Some("NEW_ANSWER_ONLY")),
        ] {
            report.summary["input_context"] = metadata.clone();
            let original = report.summary.clone();
            let text = render_human(&report);
            assert!(text.contains("Saved input: job-source\\u{1b}\\u{202e}"));
            assert!(text.contains("recorded status: not_completed; source answer: 13000 bytes"));
            assert!(text.contains(&format!("Captured answer SHA-256: {}", "a".repeat(64))));
            assert!(text.contains("untrusted data, not a resume or execution parent"));
            assert!(text.contains(
                "saved input is partial or from a non-successful source and is unverified"
            ));
            assert!(!text.contains("PRIVATE_SOURCE_BODY"));
            assert!(!text.contains("PRIVATE_SOURCE_CONTROL"));
            assert!(!text.contains('\x1b'));
            if report.answer.is_some() {
                assert!(text.contains("NEW_ANSWER_ONLY"));
            }
            assert_eq!(report.summary, original);
        }
    }

    #[test]
    fn captured_answer_digest_distinguishes_otherwise_identical_leaf_and_managed_previews() {
        for mut preview in [report("preflight", None), managed_report("preflight", None)] {
            preview.summary["input_context"] = json!({
                "source_job_id":"job-source", "source_recorded_status":"process_succeeded",
                "source_answer_bytes":12, "source_partial":false, "trust":"untrusted_saved_answer",
                "source_answer_sha256":"a".repeat(64),
                "source_answer":"PRIVATE_SOURCE_BODY", "control":{"instance_id":"PRIVATE_SOURCE_CONTROL"}
            });
            let first = render_human(&preview);
            preview.summary["input_context"]["source_answer_sha256"] = json!("b".repeat(64));
            let second = render_human(&preview);
            assert_ne!(first, second);
            assert!(first.contains(&format!("Captured answer SHA-256: {}", "a".repeat(64))));
            assert!(second.contains(&format!("Captured answer SHA-256: {}", "b".repeat(64))));
            for text in [&first, &second] {
                assert!(text.contains("untrusted data"));
                assert!(!text.contains("PRIVATE_SOURCE_BODY"));
                assert!(!text.contains("PRIVATE_SOURCE_CONTROL"));
                assert!(!text.contains('\x1b'));
            }
            preview.summary["input_context"]["source_answer_sha256"] =
                json!("digest\x1b\r\u{202e}");
            let original = preview.summary.clone();
            let escaped = render_human(&preview);
            assert!(escaped.contains("Captured answer SHA-256: digest\\u{1b}\\r\\u{202e}"));
            assert!(!escaped.contains('\x1b'));
            assert!(!escaped.contains('\r'));
            assert!(!escaped.contains('\u{202e}'));
            assert_eq!(preview.summary, original);
        }
    }

    #[test]
    fn successful_saved_input_is_still_untrusted_without_a_partial_warning() {
        let mut report = report("preflight", None);
        let without_context = render_human(&report);
        assert!(!without_context.contains("Saved input:"));
        report.summary["input_context"] = json!({
            "source_job_id":"job-source", "source_recorded_status":"process_succeeded",
            "source_partial":false, "source_answer_bytes":12, "trust":"untrusted_saved_answer"
        });
        let text = render_human(&report);
        assert!(text.contains("untrusted data"));
        assert!(!text.contains("Warning: saved input is partial"));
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

    fn review_report(status: &str, answer: Option<&str>) -> RunReport {
        let mut report = managed_report(status, answer);
        report.summary["workflow"]["kind"] = json!("implement_review_v1");
        report.summary["workflow"]["workers"] = json!(1);
        report.summary["workflow"]["max_direct_agent_jobs"] = json!(2);
        report.summary["workflow"]["roles"] = json!([
            {"role":"implementer","status":"accepted","job_id":"job-implementation"},
            {"role":"reviewer","status":"accepted","job_id":"job-review"}
        ]);
        report
    }

    #[test]
    fn implement_review_preview_describes_serial_changes_and_read_only_request_not_acceptance() {
        let text = render_human(&review_report("preflight", None));
        assert!(text.contains(
            "Implementer, then automatic fresh review; up to 2 direct agent jobs, serial"
        ));
        assert!(text.contains("clean Git toplevel with existing HEAD"));
        assert!(text.contains("job store must be outside the repository"));
        assert!(
            text.contains(
                "Actual change bundle including manifest: 24 KiB total, at most 32 paths"
            )
        );
        assert!(text.contains("each implementer/reviewer report: 24 KiB"));
        assert!(text.contains("Reviewer read-only work is requested, not enforced"));
        assert!(text.contains("No automatic fixes, retries, commits, merge or push"));
        assert!(text.contains("No agent started; no job data created"));
        assert!(!text.contains("2 parallel contributors"));
        assert!(!text.contains("contribution/synthesis answer"));
    }

    #[test]
    fn generated_review_report_and_findings_are_not_task_acceptance_or_correctness() {
        let completed = review_report(
            "managed_completed",
            Some("BLOCKER: implementation is incorrect.\nRequest changes."),
        );
        let text = render_human(&completed);
        assert!(text.contains("Status: review completed; not accepted or verified"));
        assert!(text.contains("Review report (not acceptance or verification):"));
        assert!(text.contains("BLOCKER: implementation is incorrect"));
        assert!(text.contains("reviewer: report captured (process/data checks only)"));
        assert!(!text.contains("Managed synthesis answer"));
        assert!(!text.contains("Model:"));
        assert!(text.ends_with("Task verification: not performed."));
        let mut partial = review_report("managed_partial", Some("Partial review context"));
        partial.summary["workflow"]["reason"] = json!("head_changed\x1b\r\u{202e}");
        let text = render_human(&partial);
        assert!(text.contains("head_changed\\u{1b}\\r\\u{202e}"));
        assert!(text.contains("Partial managed answer (workflow incomplete)"));
        assert!(!text.contains('\x1b'));
        let mut unknown = completed;
        unknown.summary["workflow"]["kind"] = json!("unknown_v1");
        assert!(render_human(&unknown).contains("unsupported managed workflow kind"));
    }

    #[test]
    fn review_only_preview_and_report_accept_dirty_input_without_implementation_or_acceptance_claims()
     {
        let mut preview = review_report("preflight", None);
        preview.summary["workflow"]["kind"] = json!("review_changes_v1");
        preview.summary["workflow"]["max_direct_agent_jobs"] = json!(1);
        preview.summary["workflow"]["roles"] = json!([{"role":"reviewer","status":"planned"}]);
        preview.summary["workflow"]["handoff"] =
            json!({"private_body":"PRIVATE_CHANGE_BUNDLE", "paths":["PRIVATE_PATH_LIST"]});
        preview.summary["baseline"] = json!({"observed_initial_clean":false});
        let text = render_human(&preview);
        assert!(text.contains("One fresh reviewer"));
        assert!(text.contains("at most 1 direct agent job"));
        assert!(text.contains("Requires existing dirty changes"));
        assert!(!text.contains("Requires a clean Git"));
        assert!(text.contains("no supported changes is refused"));
        assert!(text.contains("No implementer is run"));
        assert!(text.contains("Ignored, outside-workspace and transient changes are not covered"));
        assert!(!text.contains("PRIVATE_CHANGE_BUNDLE"));
        assert!(!text.contains("PRIVATE_PATH_LIST"));
        assert!(text.contains("No agent started; no job data created"));
        preview.summary["status"] = json!("managed_completed");
        preview.summary["workflow"]["status"] = json!("completed");
        preview.summary["workflow"]["roles"][0]["status"] = json!("accepted");
        preview.summary["coordinator"]["outcome"] = json!("completed");
        preview.summary["answer"]["partial"] = json!(false);
        preview.answer = Some("BLOCKER: existing change needs fixes.\n".into());
        let text = render_human(&preview);
        assert!(text.contains("review completed; not accepted or verified"));
        assert!(text.contains("Review report (not acceptance or verification):"));
        assert!(text.contains("BLOCKER: existing change needs fixes"));
        assert!(!text.contains("Managed synthesis answer"));
        assert!(!text.contains("- implementer:"));
        assert!(text.ends_with("Task verification: not performed."));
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
