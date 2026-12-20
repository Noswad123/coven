//! Separate bounded numeric DATA. No ledger payload, IDs, issuer or cold ACK parser.
use super::super::group_completion::audit::{self as group_audit, ResourceProfile};
use super::*;
use std::io::Write;

pub(crate) const MARKER: &str = "HOST_IMPORT_AUDIT_V1 ";
pub(crate) const MAX_ROW_BYTES: usize = 65536;
const HOST_FIELDS: &str = "native_frame_limit ledger_body_limit actor_error_code publication_error_code base_retained o h w invoice_bytes new_final_frames temp_promises ledger_records ledger_bytes qualified_members owned_frame_fds frame_bytes working_steal_denied original_baseline_fds live_publication_fds read_capture_fds retained_temp_claims settled_final_bytes settled_final_frames ordinary_callback_denials entered_checks";

// This is the closed source roster, not counters supplied by an audit artifact.
// ORIGINAL_BASELINE_FDS derives from K6 + the actual immutable role inputs + dirs.
pub(crate) const DESCRIPTOR_COMPONENTS: [(&str, usize); 22] = [
    ("original_profiles", 4 * 3),
    ("selected_input_executable", 1),
    ("replacement_profile_overlap", 3),
    (
        "original_and_retired_selector_observations_and_host_selector",
        5,
    ),
    ("enrolled_native_directories", 2),
    ("original_baseline", ORIGINAL_BASELINE_FDS),
    ("host_ledger", 2),
    ("split_parent_four_finals_four_read_duplicates", 1 + 4 + 4),
    ("terminal_read_capture", TERMINAL_READ_FDS),
    ("live_owner_batch_lock", 1),
    ("original_t_resources", 9),
    ("independent_t_fork_and_append", 10 + 2),
    ("original_k_prefix", 6 + 1),
    ("workspace_binding", 4 + 3),
    ("workspace_guards", 2),
    ("negative_distinct_original_t_fork", 10),
    ("domain_and_workspace_reread", 4 + 3),
    ("t_anonymous_log_reread_and_directory_sync", 4),
    ("selected_runtime_metadata", 2),
    ("tracked_temp_overlap", 4),
    ("bounded_directory_iterators_and_sync", 5),
    ("setup_ledger_writes_selector_and_entropy", 4 + 1 + 1),
];

pub(crate) fn resources(a: &super::super::group_completion::Audit) -> serde_json::Value {
    serde_json::json!({"profile":"terminal_two_imports", "not_process_peak":true,
        "source_descriptor_ceiling":DESCRIPTOR_COMPONENTS.iter().map(|(_, n)|n).sum::<usize>(),
        "components":DESCRIPTOR_COMPONENTS.map(|(code, descriptors)|serde_json::json!({"code":code,"descriptors":descriptors})),
        "selected_capture_descriptors":(a.probe.selected_descriptors.load(Ordering::Acquire)>0).then(||a.probe.selected_descriptors.load(Ordering::Acquire)),
        "selected_capture_bytes":(a.probe.selected_descriptors.load(Ordering::Acquire)>0).then(||a.probe.captured_bytes.load(Ordering::Acquire)),
        "k_bytes_cap":64*MIB,"k_frames_cap":256,"k_temps_cap":16,
        "t_bytes_cap":16*MIB,"t_frames_cap":256,"t_temps_cap":16})
}

pub(crate) fn validate_resources(r: &serde_json::Value) -> crate::Result<()> {
    group_audit::fields(
        r,
        "profile not_process_peak source_descriptor_ceiling components selected_capture_descriptors selected_capture_bytes k_bytes_cap k_frames_cap k_temps_cap t_bytes_cap t_frames_cap t_temps_cap",
    )?;
    require(
        r["profile"] == "terminal_two_imports" && r["not_process_peak"] == true,
        "host_audit_resource_profile",
    )?;
    let ceiling = DESCRIPTOR_COMPONENTS
        .iter()
        .map(|(_, n)| *n as u64)
        .sum::<u64>();
    require(
        r["source_descriptor_ceiling"].as_u64() == Some(ceiling),
        "host_audit_resource_ceiling",
    )?;
    let components = r["components"]
        .as_array()
        .ok_or(crate::Error("host_audit_components"))?;
    require(
        components.len() == DESCRIPTOR_COMPONENTS.len(),
        "host_audit_components",
    )?;
    for (component, (code, count)) in components.iter().zip(DESCRIPTOR_COMPONENTS) {
        group_audit::fields(component, "code descriptors")?;
        require(
            component["code"] == code && component["descriptors"].as_u64() == Some(count as u64),
            "host_audit_component",
        )?;
    }
    for key in ["selected_capture_descriptors", "selected_capture_bytes"] {
        require(
            r[key].is_null() || r[key].as_u64().is_some(),
            "host_audit_resource_numeric",
        )?;
    }
    require(
        r["selected_capture_descriptors"].is_null()
            || r["selected_capture_descriptors"]
                .as_u64()
                .is_some_and(|n| n <= ceiling),
        "host_audit_capture_bound",
    )?;
    for (key, expected) in [
        ("k_bytes_cap", 64 * MIB),
        ("k_frames_cap", 256),
        ("k_temps_cap", 16),
        ("t_bytes_cap", 16 * MIB),
        ("t_frames_cap", 256),
        ("t_temps_cap", 16),
    ] {
        require(
            r[key].as_u64() == Some(expected as u64),
            "host_audit_resource_cap",
        )?;
    }
    Ok(())
}

pub(crate) fn row(fault: Fault, a: &super::super::group_completion::Audit) -> serde_json::Value {
    let group = group_audit::row_for_profile(fault, a, ResourceProfile::TerminalHost);
    serde_json::json!({"schema":1,"case_fault":format!("{fault:?}"),"host":a.publication.host,"group":group})
}
pub(crate) fn emit(fault: Fault, a: &super::super::group_completion::Audit) {
    if let Ok(body) = encode(&row(fault, a))
        && body.len() + MARKER.len() + 1 <= MAX_ROW_BYTES
    {
        let mut bytes = MARKER.as_bytes().to_vec();
        bytes.extend(body);
        bytes.push(b'\n');
        let _ = std::io::stderr().lock().write_all(&bytes);
    }
}

pub(crate) fn validate_output(output: &str, expected: &[Fault]) -> crate::Result<()> {
    require(
        output.len() <= 64 * MIB && !expected.is_empty() && expected.len() <= 64,
        "host_audit_output_bound",
    )?;
    let mut seen = 0;
    for line in output.lines() {
        let Some(at) = line.find(MARKER) else {
            continue;
        };
        require(
            line.len() < MAX_ROW_BYTES && seen < expected.len(),
            "host_audit_row_bound",
        )?;
        // The shared parser rejects duplicate keys, including nested objects.
        let v = crate::native_delivery::parse_json(line[at + MARKER.len()..].as_bytes())?;
        group_audit::fields(&v, "schema case_fault host group")?;
        require(
            v["schema"].as_u64() == Some(1) && v["case_fault"] == format!("{:?}", expected[seen]),
            "host_audit_case_order",
        )?;
        group_audit::validate_row_for_profile(&v["group"], ResourceProfile::TerminalHost)?;
        require(
            v["group"]["case_fault"] == v["case_fault"],
            "host_audit_group",
        )?;
        let h = &v["host"];
        group_audit::fields(h, HOST_FIELDS)?;
        let _: HostAudit = serde_json::from_value(h.clone())?;
        require(
            h["actor_error_code"].is_null()
                || h["actor_error_code"].as_str().is_some_and(|s| {
                    s.len() <= 96
                        && s.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                }),
            "host_audit_actor_error",
        )?;
        require(
            h["publication_error_code"].is_null()
                || h["publication_error_code"].as_str().is_some_and(|s| {
                    s.len() <= 96
                        && s.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                }),
            "host_audit_publication_error",
        )?;
        let n = |key: &str| {
            h[key]
                .as_u64()
                .ok_or(crate::Error("host_audit_numeric_field"))
        };
        let o = n("o")?;
        let retained_h = o
            .checked_add((LEDGER_LIMIT + CONTROL) as u64)
            .ok_or(crate::Error("host_audit_invoice_overflow"))?;
        let invoice = retained_h
            .checked_add(W as u64)
            .ok_or(crate::Error("host_audit_invoice_overflow"))?;
        let base_total = n("base_retained")?
            .checked_add((10 * MIB) as u64)
            .ok_or(crate::Error("host_audit_invoice_overflow"))?;
        let total = base_total
            .checked_add(invoice)
            .ok_or(crate::Error("host_audit_invoice_overflow"))?;
        let minimum_retained = n("base_retained")?
            .checked_add(retained_h)
            .ok_or(crate::Error("host_audit_invoice_overflow"))?;
        require(
            o <= (64 * MIB) as u64
                && total <= (64 * MIB) as u64
                && n("native_frame_limit")? == NATIVE_FRAME_LIMIT as u64
                && n("ledger_body_limit")? == LEDGER_BODY_LIMIT as u64
                && n("h")? == retained_h
                && n("w")? == W as u64
                && n("invoice_bytes")? == invoice
                && n("new_final_frames")? == 0
                && n("temp_promises")? == 4
                && n("ledger_records")? <= 6
                && n("ledger_bytes")? <= LEDGER_LIMIT as u64
                && n("qualified_members")? <= 2
                && n("owned_frame_fds")? <= 4
                && n("settled_final_frames")? <= 4
                && n("settled_final_bytes")? <= W as u64
                && n("original_baseline_fds")? == ORIGINAL_BASELINE_FDS as u64
                && n("live_publication_fds")? <= 9
                && (h["read_capture_fds"].is_null()
                    || h["read_capture_fds"].as_u64() == Some(TERMINAL_READ_FDS as u64)),
            "host_audit_invoice",
        )?;
        let frames = h["frame_bytes"]
            .as_array()
            .ok_or(crate::Error("host_audit_frame_bytes"))?;
        require(
            frames.len() == 4
                && frames.iter().all(|v| {
                    v.is_null()
                        || v.as_u64()
                            .is_some_and(|n| n > 0 && n <= NATIVE_FRAME_LIMIT as u64)
                }),
            "host_audit_frame_bound",
        )?;
        let prepared = frames
            .iter()
            .filter_map(serde_json::Value::as_u64)
            .try_fold(0u64, |a, b| a.checked_add(b))
            .ok_or(crate::Error("host_audit_frame_bound"))?;
        require(
            n("settled_final_bytes")? <= prepared
                && n("settled_final_frames")?
                    <= frames.iter().filter(|v| !v.is_null()).count() as u64
                && n("ledger_records")?
                    >= n("qualified_members")?
                        .checked_mul(3)
                        .ok_or(crate::Error("host_audit_invoice_overflow"))?,
            "host_audit_publication_prefix",
        )?;
        let p = &v["group"]["publication"];
        let qualified = n("qualified_members")?;
        require(
            p["qualified_k_members"]
                .as_u64()
                .is_some_and(|count| count <= qualified),
            "host_audit_member_intersection",
        )?;
        for account in [
            p["receipt"]["before"].clone(),
            p["receipt"]["after"].clone(),
            p["receipt"]["post_witness"].clone(),
            p["observation"]["before"].clone(),
            p["observation"]["after"].clone(),
            p["observation"]["post_witness"].clone(),
            p["after_error"].clone(),
        ] {
            if account.is_null() {
                continue;
            }
            let a = |key: &str| {
                account[key]
                    .as_u64()
                    .ok_or(crate::Error("host_audit_accounting"))
            };
            require(
                a("retained_bytes")?.checked_add(a("reserved_bytes")?) == Some(total)
                    && a("retained_bytes")? >= minimum_retained
                    && a("frames")? == 30
                    && (20..=24).contains(&a("reserved_frames")?)
                    && a("temps")? == 4
                    && a("selected_artifacts")? == 0
                    && a("selected_bytes")? == 0
                    && a("claimed_bytes")? <= a("reserved_bytes")?
                    && a("claimed_frames")? <= a("reserved_frames")?,
                "host_audit_accounting",
            )?;
        }
        if v["group"]["error_code"].is_null() {
            require(
                n("qualified_members")? == 2
                    && n("ledger_records")? == 6
                    && n("owned_frame_fds")? == 4
                    && n("settled_final_frames")? == 4
                    && n("settled_final_bytes")? == prepared
                    && h["read_capture_fds"].as_u64() == Some(TERMINAL_READ_FDS as u64)
                    && h["ordinary_callback_denials"] == serde_json::json!([4, 4])
                    && h["retained_temp_claims"] == serde_json::json!([false, false, false, false]),
                "host_audit_success",
            )?;
            require(
                h["entered_checks"].as_array().is_some_and(|members| {
                    members.iter().all(|member| {
                        member.as_array().is_some_and(|phases| {
                            phases.iter().all(|n| n.as_u64().is_some_and(|n| n > 0))
                        })
                    })
                }),
                "host_audit_entered_boundaries",
            )?;
            let final_account = &p["observation"]["post_witness"];
            require(
                final_account["reserved_frames"].as_u64() == Some(20)
                    && final_account["claimed_bytes"].as_u64() == Some(W as u64)
                    && final_account["claimed_frames"].as_u64() == Some(0)
                    && final_account["retained_bytes"].as_u64()
                        == minimum_retained.checked_add(prepared),
                "host_audit_success_accounting",
            )?;
        }
        seen += 1;
    }
    require(seen == expected.len(), "host_audit_missing_rows")
}
