//! Bounded QA DATA only. No proofs, identifiers, payloads or capability conversion.
//! Accounting `selected` is (artifact count, bytes), never a frame counter.
use super::*;
use serde_json::{Value, json};
use std::io::Write;

pub(crate) const MARKER: &str = "GROUP_COMPLETION_AUDIT_V1 ";
pub(crate) const MAX_ROW_BYTES: usize = 64 * 1024;
const ACCOUNT_FIELDS: &str = "retained_bytes reserved_bytes frames reserved_frames temps claimed_bytes claimed_frames selected_artifacts selected_bytes";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResourceProfile {
    WholeGroup,
    TerminalHost,
}

fn error(code: Option<&'static str>) -> Option<&'static str> {
    code.map(|c| {
        if c.len() <= 96
            && c.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            c
        } else {
            "unclassified_static_error"
        }
    })
}
fn account(value: Option<&Accounting>) -> Value {
    value.map_or(Value::Null, |a| json!({
        "retained_bytes":a.inventory.retained,"reserved_bytes":a.inventory.reserved,
        "frames":a.inventory.frames,"reserved_frames":a.inventory.reserved_frames,"temps":a.inventory.temps,
        "claimed_bytes":a.claimed.0,"claimed_frames":a.claimed.1,
        "selected_artifacts":a.inventory.selected.0,"selected_bytes":a.inventory.selected.1
    }))
}
fn t_account(value: Option<&Value>) -> Value {
    value.map_or(Value::Null, |a| json!({
        "future_bytes":a["future_bytes"].as_u64(),"future_frames":a["future_frames"].as_u64(),
        "stop_bytes":a["stop_bytes"].as_u64(),"stop_frames":a["stop_frames"].as_u64(),
        "native_holds":a["native_holds"].as_object().map(|v|v.len()),
        "temps":a["temps"].as_array().map(|v|v.len()),
        "unpublished_holds":a["unpublished_holds"].as_array().map(|v|v.len()),
        "retained_frame_bytes":a["leaves"].as_array().and_then(|v| v.iter().try_fold(0u64,|n,l| n.checked_add(l["bytes"].as_u64()?))),
        "pending_revision":a["publication"]["revision"].as_u64()
        ,"pending_bytes":a["publication"]["bytes"].as_u64()
    }))
}
fn member(value: &MemberTruth) -> Value {
    json!({"attempted":value.attempted,
        "returned_committed":value.report.as_ref().map(|r|r.durability==Durability::Committed),
        "outcome":value.report.as_ref().map(|r|r.receipt.outcome),
        "stage_revision":value.report.as_ref().map(|r|r.receipt.revision),
        "current_revision":value.report.as_ref().map(|r|r.current_revision),
        "pair_encoded_bytes":(value.pair_bytes>0).then_some(value.pair_bytes),
        "witness_encoded_bytes":(value.witness_bytes>0).then_some(value.witness_bytes),
        "witness":value.witness,"before":account(value.before.as_ref()),
        "after":account(value.after.as_ref()),"post_witness":account(value.qualified_accounting.as_ref()),
        "error_code":error(value.error)})
}
pub(crate) fn row(fault: Fault, rejected_input: bool, a: &Audit) -> Value {
    let t = &a.publication.t;
    json!({"schema":1,"kind":"run","case_fault":format!("{fault:?}"),"rejected_input":rejected_input,
        "error_code":error(a.error),
        "publication":{"receipt":member(&a.publication.members[0]),"observation":member(&a.publication.members[1]),"g2":member(&a.publication.g2),
            "after_error":account(a.publication.after_error.as_ref()),"normal_rejected_members_only":a.publication.normal_rejected_members_only,
            "parent_error_code":error(a.publication.parent_qualification_error),"qualified_k_members":a.probe.members.load(Ordering::Acquire),
            "t":{"attempted":t.attempted,"intent_verified":t.intent_verified,"intent_outstanding":t.intent_outstanding,
                "stage_acknowledged":t.stage_acknowledged,"confirm_observed":t.confirm_observed,"finish_verified":t.finish_verified,
                "ordinary_returned":t.returned_result.is_some(),"ordinary_committed":t.ordinary.as_ref().map(|r|r["durability"]=="committed"),
                "pair_encoded_bytes":(t.pair_bytes>0).then_some(t.pair_bytes),"log_bytes":(t.log_bytes>0).then_some(t.log_bytes),
                "before":t_account(t.before_inventory.as_ref()),"latest":t_account(t.latest_inventory.as_ref()),
                "log_poisoned":t.log_poisoned,"original_stop_closed":t.original_stop_closed,"original_fence_set":t.original_fence_set,
                "bound_stop_closed":t.bound_stop_closed,"bound_clone_fenced":t.bound_clone_fenced}},
        "qualification":{"completion_issued":a.qualification.completion_issued,"parent_retired":a.qualification.parent_retired,
            "projection_acquired":a.probe.projection_acquired.load(Ordering::Acquire),
            "actor_read_started":a.probe.actor_read_started.load(Ordering::Acquire),"actor_read":a.qualification.actor_read,
            "actor_resources_checked":a.probe.actor_resources_checked.load(Ordering::Acquire),
            "retired_binding_checked":a.probe.retired_binding_checked.load(Ordering::Acquire),
            "gate_try_reached":a.probe.gate_try_reached.load(Ordering::Acquire),
            "consumed":a.qualification.consumed,"parent_accepted":a.qualification.parent_accepted,"g2_qualified":a.qualification.g2_qualified},
        "admission":match a.admission { AdmissionTruth::TerminalClosed=>"terminal_closed",AdmissionTruth::NormalFencedBeforeClose=>"normal_fenced_before_close" },
        "custody":{"io_entered":a.custody.io_entered,"io_fenced_while_owned":a.custody.io_fenced_while_owned,
            "parent_retired":a.custody.parent_retired,"phase_closed":a.custody.phase_closed,"drained":a.custody.drained,
            "released":a.custody.released,"joined":a.custody.joined,"teardown_fence":a.custody.teardown_fence,
            "receiver_timeout":a.probe.receiver_timeout.load(Ordering::Acquire),
            "caller_abort_unit_valid":a.probe.caller_abort_unit_valid.load(Ordering::Acquire),
            "early_release_observed":a.custody.io_entered.then(||a.probe.early_release_observed.load(Ordering::Acquire))},
        "resources":{"source_component_sum":root_descriptor_bound(),"not_process_peak":true,
            "components":ROOT_DESCRIPTOR_COMPONENTS.map(|(code,descriptors)|json!({"code":code,"descriptors":descriptors})),
            "selected_capture_descriptors":(a.probe.selected_descriptors.load(Ordering::Acquire)>0).then(||a.probe.selected_descriptors.load(Ordering::Acquire)),
            "selected_capture_bytes":(a.probe.selected_descriptors.load(Ordering::Acquire)>0).then(||a.probe.captured_bytes.load(Ordering::Acquire)),
            "k_bytes_cap":STORAGE_CEILINGS[0].0,"k_frames_cap":STORAGE_CEILINGS[0].1,"k_temps_cap":STORAGE_CEILINGS[0].2,
            "t_bytes_cap":STORAGE_CEILINGS[1].0,"t_frames_cap":STORAGE_CEILINGS[1].1,"t_temps_cap":STORAGE_CEILINGS[1].2}}
    )
}
pub(crate) fn row_for_profile(fault: Fault, a: &Audit, profile: ResourceProfile) -> Value {
    let mut value = row(fault, false, a);
    if profile == ResourceProfile::TerminalHost {
        value["resources"] = super::super::host_import::audit::resources(a);
    }
    value
}
struct Bounded(Vec<u8>);
impl Write for Bounded {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.0.len().saturating_add(bytes.len()) > MAX_ROW_BYTES {
            return Err(std::io::Error::other("group audit row bound"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn emit_row(row: &Value) {
    let mut encoded = Bounded(Vec::with_capacity(4096));
    if encoded.write_all(MARKER.as_bytes()).is_ok()
        && serde_json::to_writer(&mut encoded, row).is_ok()
        && encoded.write_all(b"\n").is_ok()
    {
        let _ = std::io::stderr().lock().write_all(&encoded.0);
    } // Missing/partial output is an artifact failure, never source authority.
}
pub(crate) fn emit(fault: Fault, rejected: bool, a: &Audit) {
    emit_row(&row(fault, rejected, a));
}
pub(crate) fn emit_preconstruction_refusal(code: &'static str) {
    emit_row(
        &json!({"schema":1,"kind":"preconstruction_refusal","case_fault":"ForeignAdmission",
        "rejected_input":false,"error_code":error(Some(code)),"publication":null,"qualification":null,
        "admission":"normal_fenced_before_close","custody":null,"resources":null}),
    );
}
pub(crate) fn fields(v: &Value, names: &str) -> crate::Result<()> {
    require(
        v.as_object().is_some_and(|o| {
            o.len() == names.split_whitespace().count()
                && names.split_whitespace().all(|n| o.contains_key(n))
        }),
        "group_audit_schema",
    )
}
fn numeric_object(v: &Value, names: &str) -> crate::Result<()> {
    fields(v, names)?;
    require(
        v.as_object().unwrap().iter().all(|(k, v)| {
            v.as_u64().is_some()
                || (matches!(k.as_str(), "pending_revision" | "pending_bytes") && v.is_null())
        }),
        "group_audit_numeric",
    )
}
fn code(v: &Value) -> crate::Result<()> {
    require(
        v.is_null()
            || v.as_str().is_some_and(|s| {
                s.len() <= 96
                    && s.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            }),
        "group_audit_code",
    )
}
pub(crate) fn validate_row(v: &Value) -> crate::Result<()> {
    validate_row_for_profile(v, ResourceProfile::WholeGroup)
}
pub(crate) fn validate_row_for_profile(v: &Value, profile: ResourceProfile) -> crate::Result<()> {
    fields(
        v,
        "schema kind case_fault rejected_input error_code publication qualification admission custody resources",
    )?;
    require(
        v["schema"] == 1
            && v["rejected_input"].is_boolean()
            && v["case_fault"]
                .as_str()
                .is_some_and(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric())),
        "group_audit_schema",
    )?;
    code(&v["error_code"])?;
    if v["kind"] == "preconstruction_refusal" {
        return require(
            profile == ResourceProfile::WholeGroup
                && v["case_fault"] == "ForeignAdmission"
                && v["error_code"] == "group_original_admission"
                && v["admission"] == "normal_fenced_before_close"
                && v["rejected_input"] == false
                && ["publication", "qualification", "custody", "resources"]
                    .iter()
                    .all(|k| v[k].is_null()),
            "group_audit_preconstruction",
        );
    }
    require(
        v["kind"] == "run"
            && matches!(
                v["admission"].as_str(),
                Some("terminal_closed" | "normal_fenced_before_close")
            ),
        "group_audit_schema",
    )?;
    let p = &v["publication"];
    fields(
        p,
        "receipt observation g2 after_error normal_rejected_members_only parent_error_code qualified_k_members t",
    )?;
    require(
        p["qualified_k_members"].as_u64().is_some_and(|n| n <= 2),
        "group_audit_numeric",
    )?;
    require(
        p["normal_rejected_members_only"].is_boolean(),
        "group_audit_schema",
    )?;
    code(&p["parent_error_code"])?;
    for name in ["receipt", "observation", "g2"] {
        let m = &p[name];
        fields(
            m,
            "attempted returned_committed outcome stage_revision current_revision pair_encoded_bytes witness_encoded_bytes witness before after post_witness error_code",
        )?;
        require(
            m["attempted"].is_boolean()
                && m["witness"].is_boolean()
                && (m["returned_committed"].is_null() || m["returned_committed"].is_boolean()),
            "group_audit_schema",
        )?;
        code(&m["error_code"])?;
        require(
            m["outcome"].is_null()
                || matches!(m["outcome"].as_str(), Some("recorded" | "rejected")),
            "group_audit_schema",
        )?;
        for key in [
            "stage_revision",
            "current_revision",
            "pair_encoded_bytes",
            "witness_encoded_bytes",
        ] {
            require(
                m[key].is_null() || m[key].as_u64().is_some(),
                "group_audit_numeric",
            )?;
        }
        for key in ["before", "after", "post_witness"] {
            if !m[key].is_null() {
                numeric_object(&m[key], ACCOUNT_FIELDS)?;
            }
        }
    }
    if !p["after_error"].is_null() {
        numeric_object(&p["after_error"], ACCOUNT_FIELDS)?;
    }
    let t = &p["t"];
    fields(
        t,
        "attempted intent_verified intent_outstanding stage_acknowledged confirm_observed finish_verified ordinary_returned ordinary_committed pair_encoded_bytes log_bytes before latest log_poisoned original_stop_closed original_fence_set bound_stop_closed bound_clone_fenced",
    )?;
    for key in [
        "attempted",
        "intent_verified",
        "intent_outstanding",
        "stage_acknowledged",
        "confirm_observed",
        "finish_verified",
        "ordinary_returned",
        "log_poisoned",
        "original_stop_closed",
        "original_fence_set",
        "bound_stop_closed",
        "bound_clone_fenced",
    ] {
        require(t[key].is_boolean(), "group_audit_schema")?;
    }
    require(
        t["ordinary_committed"].is_null() || t["ordinary_committed"].is_boolean(),
        "group_audit_schema",
    )?;
    for key in ["pair_encoded_bytes", "log_bytes"] {
        require(
            t[key].is_null() || t[key].as_u64().is_some(),
            "group_audit_numeric",
        )?;
    }
    for key in ["before", "latest"] {
        if !t[key].is_null() {
            numeric_object(
                &t[key],
                "future_bytes future_frames stop_bytes stop_frames native_holds temps unpublished_holds retained_frame_bytes pending_revision pending_bytes",
            )?;
        }
    }
    fields(
        &v["qualification"],
        "completion_issued parent_retired projection_acquired actor_read_started actor_read actor_resources_checked retired_binding_checked gate_try_reached consumed parent_accepted g2_qualified",
    )?;
    fields(
        &v["custody"],
        "io_entered io_fenced_while_owned parent_retired phase_closed drained released joined teardown_fence receiver_timeout caller_abort_unit_valid early_release_observed",
    )?;
    require(
        v["qualification"]
            .as_object()
            .unwrap()
            .values()
            .all(Value::is_boolean),
        "group_audit_schema",
    )?;
    require(
        v["custody"]
            .as_object()
            .unwrap()
            .iter()
            .all(|(key, value)| {
                value.is_boolean() || (key == "early_release_observed" && value.is_null())
            }),
        "group_audit_schema",
    )?;
    let r = &v["resources"];
    if profile == ResourceProfile::TerminalHost {
        super::super::host_import::audit::validate_resources(r)?;
        let q = &v["qualification"];
        require(
            v["rejected_input"] == false
                && p["normal_rejected_members_only"] == false
                && p["g2"] == member(&MemberTruth::default())
                && q["g2_qualified"] == false,
            "host_audit_terminal_no_continuation",
        )?;
        for name in ["receipt", "observation"] {
            let m = &p[name];
            require(
                !m["returned_committed"].is_null()
                    || ["outcome", "stage_revision", "current_revision"]
                        .iter()
                        .all(|key| m[key].is_null()),
                "host_audit_terminal_member_report",
            )?;
            if m["witness"] == true {
                require(
                    m["attempted"] == true
                        && m["returned_committed"] == true
                        && m["outcome"] == "recorded"
                        && m["post_witness"].is_object(),
                    "host_audit_terminal_member_witness",
                )?;
            }
        }
        if q["consumed"] == true {
            require(
                [
                    "completion_issued",
                    "parent_retired",
                    "projection_acquired",
                    "actor_read_started",
                    "actor_read",
                    "actor_resources_checked",
                    "retired_binding_checked",
                    "gate_try_reached",
                ]
                .iter()
                .all(|key| q[key] == true)
                    && p["qualified_k_members"] == 2
                    && p["receipt"]["witness"] == true
                    && p["observation"]["witness"] == true
                    && t["ordinary_committed"] == true
                    && t["finish_verified"] == true
                    && t["stage_acknowledged"] == true
                    && t["confirm_observed"] == true
                    && v["custody"]["parent_retired"] == true
                    && v["custody"]["phase_closed"] == true,
                "host_audit_terminal_completion",
            )?;
        }
        require(
            q["parent_accepted"] != true || q["consumed"] == true,
            "host_audit_terminal_acceptance",
        )?;
        require(
            v["admission"] != "terminal_closed" || q["consumed"] == true,
            "host_audit_terminal_closed",
        )?;
        return require(
            !v["error_code"].is_null()
                || (v["admission"] == "terminal_closed" && q["parent_accepted"] == true),
            "host_audit_terminal_success",
        );
    }
    fields(
        r,
        "source_component_sum not_process_peak components selected_capture_descriptors selected_capture_bytes k_bytes_cap k_frames_cap k_temps_cap t_bytes_cap t_frames_cap t_temps_cap",
    )?;
    require(
        r["source_component_sum"] == root_descriptor_bound()
            && r["not_process_peak"] == true
            && r["components"]
                .as_array()
                .is_some_and(|c| c.len() == ROOT_DESCRIPTOR_COMPONENTS.len()),
        "group_audit_resource_model",
    )?;
    for key in ["selected_capture_descriptors", "selected_capture_bytes"] {
        require(
            r[key].is_null() || r[key].as_u64().is_some(),
            "group_audit_numeric",
        )?;
    }
    for (name, value) in [
        ("k_bytes_cap", STORAGE_CEILINGS[0].0),
        ("k_frames_cap", STORAGE_CEILINGS[0].1),
        ("k_temps_cap", STORAGE_CEILINGS[0].2),
        ("t_bytes_cap", STORAGE_CEILINGS[1].0),
        ("t_frames_cap", STORAGE_CEILINGS[1].1),
        ("t_temps_cap", STORAGE_CEILINGS[1].2),
    ] {
        require(r[name] == value, "group_audit_resource_model")?;
    }
    for (component, (code, count)) in r["components"]
        .as_array()
        .unwrap()
        .iter()
        .zip(ROOT_DESCRIPTOR_COMPONENTS)
    {
        fields(component, "code descriptors")?;
        require(
            component["code"] == code && component["descriptors"] == count,
            "group_audit_resource_model",
        )?;
    }
    Ok(())
}
/// QA artifact validation only: expected rows are supplied per independently
/// identified Rust case, not used as admission or completion authority.
pub(crate) fn validate_output(output: &str, expected: &[Fault]) -> crate::Result<()> {
    require(
        output.len() <= 64 * 1024 * 1024 && !expected.is_empty() && expected.len() <= 64,
        "group_audit_output_bound",
    )?;
    let mut count = 0;
    for line in output.lines() {
        if let Some(at) = line.find(MARKER) {
            require(line.len() <= MAX_ROW_BYTES, "group_audit_row_bound")?;
            let value: Value = serde_json::from_str(&line[at + MARKER.len()..])?;
            validate_row(&value)?;
            require(
                expected
                    .get(count)
                    .is_some_and(|f| value["case_fault"] == format!("{f:?}")),
                "group_audit_row_order",
            )?;
            count += 1;
        }
    }
    require(count == expected.len(), "group_audit_missing_or_extra_row")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_accounting_units_are_artifacts_and_bytes() {
        let data = Accounting {
            inventory: BudgetInventory {
                retained: 0,
                reserved: 0,
                frames: 0,
                reserved_frames: 0,
                temps: 0,
                selected: (3, 21),
            },
            claimed: (0, 0),
        };
        let encoded = serde_json::to_string(&account(Some(&data))).unwrap();
        let decoded: Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(
            decoded,
            json!({
                "retained_bytes": 0, "reserved_bytes": 0,
                "frames": 0, "reserved_frames": 0, "temps": 0,
                "claimed_bytes": 0, "claimed_frames": 0,
                "selected_artifacts": 3, "selected_bytes": 21
            })
        );
        numeric_object(&decoded, ACCOUNT_FIELDS).unwrap();
        assert!(decoded.get("selected_frames").is_none());

        let mut obsolete = decoded;
        let fields = obsolete.as_object_mut().unwrap();
        let artifacts = fields.remove("selected_artifacts").unwrap();
        fields.insert("selected_frames".into(), artifacts);
        assert!(numeric_object(&obsolete, ACCOUNT_FIELDS).is_err());
    }
}
