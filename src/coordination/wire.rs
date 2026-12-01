//! Closed shared v1 validators. No DTO here is an execution grant.
use super::codec::*;
use crate::{Result, error::require};
use serde_json::{Value, json};

pub fn caller(v: &Value) -> Result<()> {
    fields(v, "authority_id run_id assignment_id attempt_id")?;
    for k in ["authority_id", "run_id", "assignment_id", "attempt_id"] {
        id(&v[k])?;
    }
    Ok(())
}
fn contract(v: &Value) -> Result<()> {
    require(v["contract"] == CONTRACT, "coordination_wire_version")
}
fn relative(s: &str) -> bool {
    !s.is_empty()
        && !s.contains('\\')
        && !s
            .chars()
            .any(|c| c <= '\u{1f}' || ('\u{7f}'..='\u{9f}').contains(&c))
        && s.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
}
pub fn roots(v: &Value) -> Result<()> {
    let a = list(v)?;
    require((1..=16).contains(&a.len()), "coordination_roots_limit")?;
    for r in a {
        let s = text(r)?;
        require(
            s.starts_with('/') && relative(&s[1..]),
            "coordination_invalid_root",
        )?;
    }
    require(
        a.windows(2).all(|w| w[0].as_str() < w[1].as_str()),
        "coordination_roots_order",
    )
}
pub fn inputs(v: &Value, read_roots: &Value) -> Result<()> {
    fields(v, "files")?;
    roots(read_roots)?;
    let a = list(&v["files"])?;
    require(a.len() <= 256, "coordination_files_limit")?;
    let mut prior = None;
    let mut total = 0;
    for f in a {
        fields(f, "root_index path bytes sha256")?;
        let root = uint(&f["root_index"])?;
        let path = text(&f["path"])?;
        require(
            root < list(read_roots)?.len() as u64 && relative(path),
            "coordination_manifest_path",
        )?;
        let key = (root, path);
        require(prior.is_none_or(|p| p < key), "coordination_manifest_order")?;
        prior = Some(key);
        let size = uint(&f["bytes"])?;
        require(size <= 1_048_576, "coordination_file_limit")?;
        total += size;
        digest(&f["sha256"])?;
    }
    require(total <= 8 * 1_048_576, "coordination_source_limit")
}
pub fn policy(v: &Value) -> Result<()> {
    fields(
        v,
        "child_execution inherited_grants limits permission_escalation profile read_roots retain_secret_guardrails shell tools worker_network write_roots",
    )?;
    for k in [
        "child_execution",
        "inherited_grants",
        "permission_escalation",
        "shell",
        "worker_network",
    ] {
        require(v[k] == "deny", "coordination_readonly_ceiling")?;
    }
    require(
        v["profile"] == "readonly-linux.v1"
            && v["retain_secret_guardrails"] == true
            && v["write_roots"] == json!([]),
        "coordination_readonly_ceiling",
    )?;
    require(
        v["limits"]
            == json!({"attempt_ms":60000,"context_bytes":65536,"files":256,"source_file_bytes":1048576,"source_total_bytes":8388608,"tool_output_bytes":65536,"tool_rounds":8}),
        "coordination_policy_limits",
    )?;
    let a = list(&v["tools"])?;
    for t in a {
        choice(t, "read_file search_files")?;
    }
    require(
        a.windows(2).all(|w| w[0].as_str() < w[1].as_str()),
        "coordination_tools_order",
    )?;
    roots(&v["read_roots"])
}
pub fn request(v: &Value) -> Result<()> {
    fields(v, "contract operation caller request_id payload")?;
    contract(v)?;
    caller(&v["caller"])?;
    id(&v["request_id"])?;
    let p = &v["payload"];
    match text(&v["operation"])? {
        "reserve" => {
            fields(p, "purpose pool units")?;
            choice(&p["purpose"], "investigate contribute compose verify")?;
            id(&p["pool"])?;
            require(p["units"] == 1, "coordination_units")
        }
        "admit" => {
            fields(
                p,
                "reservation_ref assignment_revision authorization_ref context_utf8 context_sha256 inputs inputs_sha256 provider policy",
            )?;
            exact_ref(&p["reservation_ref"])?;
            exact_ref(&p["authorization_ref"])?;
            uint(&p["assignment_revision"])?;
            let context = text(&p["context_utf8"])?;
            require(
                context.len() <= 65536 && p["context_sha256"] == bytes_hash(context.as_bytes()),
                "coordination_context_hash",
            )?;
            policy(&p["policy"])?;
            inputs(&p["inputs"], &p["policy"]["read_roots"])?;
            require(
                p["inputs_sha256"] == structured_hash("inputs", &p["inputs"])?,
                "coordination_inputs_hash",
            )?;
            fields(&p["provider"], "provider_id model_id credential_ref")?;
            id(&p["provider"]["provider_id"])?;
            id(&p["provider"]["model_id"])?;
            nullable_ref(&p["provider"]["credential_ref"])
        }
        "cancel" => {
            fields(p, "reservation_ref execution_id")?;
            exact_ref(&p["reservation_ref"])?;
            if !p["execution_id"].is_null() {
                id(&p["execution_id"])?;
            }
            Ok(())
        }
        _ => Err(crate::Error("coordination_wire_operation")),
    }
}
pub fn receipt(v: &Value) -> Result<()> {
    fields(
        v,
        "contract operation caller request_id request_sha256 outcome reason authority_revision facts",
    )?;
    contract(v)?;
    caller(&v["caller"])?;
    id(&v["request_id"])?;
    digest(&v["request_sha256"])?;
    uint(&v["authority_revision"])?;
    choice(&v["operation"], "reserve admit cancel")?;
    let f = &v["facts"];
    if v["outcome"] == "rejected" {
        fields(f, "execution_authorized execution_id reservation_ref")?;
        require(
            f["execution_authorized"] == false
                && f["execution_id"].is_null()
                && !text(&v["reason"])?.is_empty(),
            "coordination_rejection_facts",
        )?;
        return nullable_ref(&f["reservation_ref"]);
    }
    require(v["reason"].is_null(), "coordination_success_reason")?;
    match (text(&v["operation"])?, text(&v["outcome"])?) {
        ("reserve", "reserved") => {
            fields(
                f,
                "reservation_id native_session_id native_task_id pool units execution_authorized",
            )?;
            for k in [
                "reservation_id",
                "native_session_id",
                "native_task_id",
                "pool",
            ] {
                id(&f[k])?;
            }
            require(
                f["units"] == 1 && f["execution_authorized"] == false,
                "coordination_reserved_facts",
            )
        }
        ("admit", "admitted") => {
            fields(
                f,
                "reservation_ref native_session_id native_task_id execution_id policy_sha256 context_sha256 inputs_sha256 execution_authorized",
            )?;
            exact_ref(&f["reservation_ref"])?;
            for k in ["native_session_id", "native_task_id", "execution_id"] {
                id(&f[k])?;
            }
            for k in ["policy_sha256", "context_sha256", "inputs_sha256"] {
                digest(&f[k])?;
            }
            require(
                f["execution_authorized"] == true,
                "coordination_admitted_facts",
            )
        }
        ("cancel", "cancel_acknowledged") => {
            fields(
                f,
                "reservation_ref execution_id cancellation_id local_termination capacity_released",
            )?;
            exact_ref(&f["reservation_ref"])?;
            id(&f["cancellation_id"])?;
            require(f["capacity_released"].is_boolean(), "coordination_bool")?;
            if f["execution_id"].is_null() {
                require(
                    f["local_termination"] == "observed_no_execution",
                    "coordination_cancel_facts",
                )
            } else {
                id(&f["execution_id"])?;
                require(
                    f["local_termination"] == "not_observed" && f["capacity_released"] == false,
                    "coordination_cancel_facts",
                )
            }
        }
        _ => Err(crate::Error("coordination_receipt_outcome")),
    }
}
pub fn receipt_ref(v: &Value) -> Result<Value> {
    receipt(v)?;
    let key = match text(&v["outcome"])? {
        "reserved" => &v["facts"]["reservation_id"],
        "cancel_acknowledged" => &v["facts"]["cancellation_id"],
        _ => &v["request_id"],
    };
    Ok(json!({"id":key,"sha256":structured_hash("receipt", v)?}))
}

/// A conflict is not a receipt and cannot overwrite a frozen decision.
pub fn conflict(v: &Value) -> Result<()> {
    fields(
        v,
        "contract operation caller request_id request_sha256 outcome reason prior_receipt_ref",
    )?;
    contract(v)?;
    caller(&v["caller"])?;
    id(&v["request_id"])?;
    choice(&v["operation"], "reserve admit cancel")?;
    digest(&v["request_sha256"])?;
    require(
        v["outcome"] == "conflict" && !text(&v["reason"])?.is_empty(),
        "coordination_conflict_fields",
    )?;
    nullable_ref(&v["prior_receipt_ref"])
}
pub fn pair(req: &Value, rec: &Value) -> Result<()> {
    request(req)?;
    receipt(rec)?;
    for k in ["caller", "operation", "request_id"] {
        require(req[k] == rec[k], "coordination_receipt_binding")?;
    }
    require(
        rec["request_sha256"] == structured_hash(text(&req["operation"])?, req)?,
        "coordination_receipt_hash",
    )?;
    if rec["outcome"] == "reserved" {
        for k in ["pool", "units"] {
            require(
                req["payload"][k] == rec["facts"][k],
                "coordination_reserve_binding",
            )?;
        }
    }
    if rec["outcome"] == "admitted" {
        for k in ["reservation_ref", "context_sha256", "inputs_sha256"] {
            require(
                req["payload"][k] == rec["facts"][k],
                "coordination_admit_binding",
            )?;
        }
        require(
            rec["facts"]["policy_sha256"] == structured_hash("policy", &req["payload"]["policy"])?,
            "coordination_policy_hash",
        )?;
    }
    if rec["outcome"] == "cancel_acknowledged" {
        for k in ["reservation_ref", "execution_id"] {
            require(
                req["payload"][k] == rec["facts"][k],
                "coordination_cancel_binding",
            )?;
        }
    }
    Ok(())
}
pub fn seal(v: &Value) -> Result<()> {
    fields(
        v,
        "contract caller reservation_ref admission_ref request_sha256 policy_sha256 context_sha256 inputs_sha256 native_session_id native_task_id execution_id result transcript local_termination terminal_cause semantic_acceptance",
    )?;
    contract(v)?;
    caller(&v["caller"])?;
    for k in ["reservation_ref", "admission_ref"] {
        exact_ref(&v[k])?;
    }
    for k in [
        "request_sha256",
        "policy_sha256",
        "context_sha256",
        "inputs_sha256",
    ] {
        digest(&v[k])?;
    }
    for k in ["native_session_id", "native_task_id", "execution_id"] {
        id(&v[k])?;
    }
    fields(&v["result"], "id bytes sha256")?;
    fields(&v["transcript"], "id bytes sha256 first_event last_event")?;
    for (k, limit) in [("result", 1_048_576), ("transcript", 8 * 1_048_576)] {
        id(&v[k]["id"])?;
        digest(&v[k]["sha256"])?;
        require(
            uint(&v[k]["bytes"])? <= limit,
            "coordination_artifact_limit",
        )?;
    }
    let first = uint(&v["transcript"]["first_event"])?;
    require(
        first >= 1 && first <= uint(&v["transcript"]["last_event"])?,
        "coordination_transcript_range",
    )?;
    require(
        v["local_termination"] == "observed" && v["semantic_acceptance"] == "unestablished",
        "coordination_seal_not_acceptance",
    )?;
    choice(&v["terminal_cause"], "completed failed cancelled")
}
pub fn seal_ref(v: &Value) -> Result<Value> {
    seal(v)?;
    Ok(json!({"id":v["result"]["id"],"sha256":structured_hash("seal",v)?}))
}
pub fn observation(v: &Value, verified_seal: Option<&Value>) -> Result<()> {
    fields(
        v,
        "contract caller reservation_ref admission_ref native_session_id native_task_id execution_id authority_revision observed_at_unix_ms basis live_status state cancellation_ref local_termination terminal_cause result_ref",
    )?;
    contract(v)?;
    caller(&v["caller"])?;
    exact_ref(&v["reservation_ref"])?;
    for k in ["admission_ref", "cancellation_ref", "result_ref"] {
        nullable_ref(&v[k])?;
    }
    for k in ["native_session_id", "native_task_id"] {
        id(&v[k])?;
    }
    for k in ["authority_revision", "observed_at_unix_ms"] {
        uint(&v[k])?;
    }
    require(
        v["basis"] == "persisted_authority" && v["live_status"] == "unestablished",
        "coordination_observation_basis",
    )?;
    choice(
        &v["state"],
        "reserved admitted start_unknown running result_available failed cancel_requested terminated",
    )?;
    choice(
        &v["local_termination"],
        "not_observed observed observed_no_execution",
    )?;
    require(
        v["admission_ref"].is_null() == v["execution_id"].is_null(),
        "coordination_admission_nullability",
    )?;
    if !v["execution_id"].is_null() {
        id(&v["execution_id"])?;
    }
    if v["state"] == "reserved" {
        require(
            v["admission_ref"].is_null(),
            "coordination_reserved_observation",
        )?;
    }
    if matches!(
        v["state"].as_str(),
        Some("admitted" | "start_unknown" | "running" | "result_available")
    ) {
        require(
            !v["admission_ref"].is_null(),
            "coordination_execution_required",
        )?;
    }
    if v["local_termination"] == "observed_no_execution" {
        require(v["execution_id"].is_null(), "coordination_no_execution")?;
    }
    let terminal = matches!(
        v["state"].as_str(),
        Some("result_available" | "failed" | "terminated")
    );
    if terminal {
        choice(
            &v["terminal_cause"],
            "completed failed cancelled deadline unknown",
        )?;
    } else {
        require(
            v["terminal_cause"].is_null(),
            "coordination_nonterminal_cause",
        )?;
    }
    if v["state"] == "result_available" {
        require(!v["result_ref"].is_null(), "coordination_result_required")?;
    }
    if !v["result_ref"].is_null() {
        let s = verified_seal.ok_or(crate::Error("coordination_unverified_seal"))?;
        require(
            v["result_ref"] == seal_ref(s)?
                && v["local_termination"] == "observed"
                && v["terminal_cause"] == s["terminal_cause"],
            "coordination_result_observation",
        )?;
        for k in [
            "caller",
            "reservation_ref",
            "admission_ref",
            "native_session_id",
            "native_task_id",
            "execution_id",
        ] {
            require(v[k] == s[k], "coordination_observation_seal_binding")?;
        }
    }
    if let Some(s) = verified_seal {
        terminal_seal_consistency(v, s)?;
    }
    Ok(())
}

/// Reconcile terminal facts regardless of whether result availability has been
/// published yet. Nonterminal observations can precede the runtime-owned seal.
pub(super) fn terminal_seal_consistency(o: &Value, s: &Value) -> Result<()> {
    seal(s)?;
    if matches!(
        o["state"].as_str(),
        Some("failed" | "terminated" | "result_available")
    ) {
        require(
            o["terminal_cause"] == s["terminal_cause"]
                && o["local_termination"] != "observed_no_execution",
            "coordination_terminal_seal_conflict",
        )?;
        for k in [
            "caller",
            "reservation_ref",
            "admission_ref",
            "native_session_id",
            "native_task_id",
            "execution_id",
        ] {
            require(o[k] == s[k], "coordination_terminal_seal_conflict")?;
        }
    }
    Ok(())
}
pub fn lookup(v: &Value, verified_seal: Option<&Value>) -> Result<()> {
    fields(v, "contract selector outcome receipt_ref receipt current")?;
    contract(v)?;
    fields(
        &v["selector"],
        "contract caller target_operation request_id",
    )?;
    contract(&v["selector"])?;
    caller(&v["selector"]["caller"])?;
    choice(&v["selector"]["target_operation"], "reserve admit cancel")?;
    id(&v["selector"]["request_id"])?;
    if v["outcome"] == "not_found" {
        return require(
            v["receipt_ref"].is_null() && v["receipt"].is_null() && v["current"].is_null(),
            "coordination_lookup_nullability",
        );
    }
    require(
        v["outcome"] == "found" && v["receipt_ref"] == receipt_ref(&v["receipt"])?,
        "coordination_lookup_receipt",
    )?;
    for (a, b) in [
        ("caller", "caller"),
        ("request_id", "request_id"),
        ("target_operation", "operation"),
    ] {
        require(
            v["selector"][a] == v["receipt"][b],
            "coordination_lookup_binding",
        )?;
    }
    if !v["current"].is_null() {
        observation(&v["current"], verified_seal)?;
        require(
            v["current"]["caller"] == v["selector"]["caller"],
            "coordination_lookup_binding",
        )?;
        let r = &v["receipt"];
        let o = &v["current"];
        require(
            uint(&o["authority_revision"])? >= uint(&r["authority_revision"])?,
            "coordination_lookup_revision",
        )?;
        match r["outcome"].as_str() {
            Some("reserved") => {
                require(
                    o["reservation_ref"] == v["receipt_ref"],
                    "coordination_lookup_reservation",
                )?;
                for k in ["native_session_id", "native_task_id"] {
                    require(o[k] == r["facts"][k], "coordination_lookup_native_binding")?;
                }
            }
            Some("admitted") => {
                require(
                    o["admission_ref"] == v["receipt_ref"],
                    "coordination_lookup_admission",
                )?;
                for k in [
                    "reservation_ref",
                    "native_session_id",
                    "native_task_id",
                    "execution_id",
                ] {
                    require(o[k] == r["facts"][k], "coordination_lookup_native_binding")?;
                }
            }
            Some("cancel_acknowledged") => {
                require(
                    o["cancellation_ref"] == v["receipt_ref"],
                    "coordination_lookup_cancellation",
                )?;
                for k in ["reservation_ref", "execution_id"] {
                    require(o[k] == r["facts"][k], "coordination_lookup_native_binding")?;
                }
            }
            Some("rejected") => {
                require(
                    r["facts"]["reservation_ref"] == o["reservation_ref"],
                    "coordination_lookup_rejection_binding",
                )?;
            }
            _ => {}
        }
    } else {
        require(
            v["receipt"]["outcome"] == "rejected"
                && v["receipt"]["facts"]["reservation_ref"].is_null(),
            "coordination_lookup_current_required",
        )?;
    }
    Ok(())
}
pub fn read_response(v: &Value, result: bool, verified_seal: Option<&Value>) -> Result<()> {
    fields(
        v,
        if result {
            "contract selector outcome observation seal_ref seal"
        } else {
            "contract selector outcome observation"
        },
    )?;
    contract(v)?;
    fields(&v["selector"], "contract caller reservation_ref")?;
    contract(&v["selector"])?;
    caller(&v["selector"]["caller"])?;
    exact_ref(&v["selector"]["reservation_ref"])?;
    if v["outcome"] == "not_found" {
        return require(
            v["observation"].is_null()
                && (!result || (v["seal"].is_null() && v["seal_ref"].is_null())),
            "coordination_read_nullability",
        );
    }
    require(
        v["outcome"] == if result { "available" } else { "found" }
            || (result && v["outcome"] == "not_available"),
        "coordination_read_outcome",
    )?;
    observation(&v["observation"], verified_seal)?;
    for k in ["caller", "reservation_ref"] {
        require(
            v["selector"][k] == v["observation"][k],
            "coordination_read_binding",
        )?;
    }
    if result {
        if v["outcome"] == "available" {
            require(
                verified_seal == Some(&v["seal"])
                    && v["seal_ref"] == seal_ref(&v["seal"])?
                    && v["observation"]["result_ref"] == v["seal_ref"],
                "coordination_result_response",
            )?;
        } else {
            require(
                v["seal"].is_null() && v["seal_ref"].is_null(),
                "coordination_read_nullability",
            )?;
        }
    }
    Ok(())
}
