//! Bounded selected-source context packets; no native execution or implicit grants.
//!
//! Closed JSON DTOs and the cooperative local trust boundary are specified in
//! `docs/architecture/CONTEXT_PACKETS_V1.md`. No filesystem discovery is performed.
mod read;
mod schema;

pub(crate) use read::SelectedFile;

/// Shared anchored traversal; callers must establish their own selection authority.
pub(crate) fn read_selected(root: &str, path: &str, limit: usize) -> crate::Result<SelectedFile> {
    read::selected(root, path, limit)
}

use crate::coordination::{codec, wire};
use crate::{Result, error::require};
use schema::*;
use serde_json::{Value, json};

pub const CONTRACT: &str = "coven.context-packets.v1";

/// Trusted local controller seam. Implementations must resolve complete applicable
/// rules and current exact facts for this Caller/revision, never trust worker prose.
/// Returning a JSON catalog is not authentication or a native execution grant.
pub trait SelectionAuthority {
    fn select(&self, caller: &Value, assignment_revision: u64) -> Result<Value>;
}

/// Resolve explicit selected bytes. Every refusal returns a blocked, fixed-code
/// report with no partial packet. Structural readiness never authorizes dispatch.
pub fn resolve(raw: &[u8], authority: &dyn SelectionAuthority) -> Value {
    match build(raw, authority) {
        Ok(packet) => {
            let result = report(Some(packet), None);
            match codec::canonical(&result) {
                Ok(bytes) if bytes.len() <= codec::MAX_BYTES => result,
                _ => report(None, Some("context_packets_report_limit")),
            }
        }
        Err(error) => report(None, Some(error.code())),
    }
}

fn report(packet: Option<Value>, code: Option<&str>) -> Value {
    json!({"contract":CONTRACT,
        "readiness":if packet.is_some() {"structurally_ready"} else {"blocked"},
        "diagnostics":code.map(|code| vec![json!({"code":code})]).unwrap_or_default(),
        "packet":packet,"native_qualification":"unestablished","execution_authorized":false})
}

/// Adapter for parent-owned CLI registration. No default authority is supplied.
/// Usage: `resolve --request-root ABS --request-path REL`; exit 0 = structural only.
pub fn command(args: &[String], authority: &dyn SelectionAuthority) -> Result<(Value, i32)> {
    require(
        args.len() == 5
            && args[0] == "resolve"
            && args[1] == "--request-root"
            && args[3] == "--request-path",
        "context_packets_cli_arguments",
    )?;
    wire::roots(&json!([args[2]]))?;
    path(&args[4])?;
    let result = match read::selected(&args[2], &args[4], codec::MAX_BYTES) {
        Ok(file) => resolve(&file.bytes, authority),
        Err(e) => report(None, Some(e.code())),
    };
    let status = if result["packet"].is_null() { 1 } else { 0 };
    Ok((result, status))
}

fn build(raw: &[u8], authority: &dyn SelectionAuthority) -> Result<Value> {
    build_with_recheck(raw, authority, || Ok(()))
}

fn build_with_recheck(
    raw: &[u8],
    authority: &dyn SelectionAuthority,
    before_recheck: impl FnOnce() -> Result<()>,
) -> Result<Value> {
    let request = codec::decode(raw)?;
    request_schema(&request)?;
    let catalog = authority.select(&request["caller"], uint(&request["assignment_revision"])?)?;
    catalog_schema(&catalog)?;
    require(
        catalog["caller"] == request["caller"]
            && catalog["assignment_revision"] == request["assignment_revision"],
        "context_packets_assignment_drift",
    )?;
    for action in array(&request["requested_actions"])? {
        require(
            array(&catalog["action_ceiling"])?.contains(action),
            "context_packets_action_ceiling",
        )?;
    }
    let sources = array(&catalog["sources"])?;
    for source in sources {
        if matches!(
            text(&source["classification"])?,
            "rule" | "accepted_contract" | "requirement" | "decision"
        ) && array(&source["audiences"])?.contains(&request["purpose"])
        {
            let kind = requirement_kind(text(&source["classification"])?).unwrap();
            require(
                array(&catalog["requirements"][kind])?.contains(&source["source_ref"]),
                "context_packets_incomplete_mandatory_set",
            )?;
        }
    }
    let selections = array(&request["selections"])?;
    let mut selected = Vec::new();
    let mut prior = None;
    for selection in selections {
        let source = find(sources, &selection["source_ref"])?;
        let key = (uint(&source["root_index"])?, text(&source["path"])?);
        require(
            prior.is_none_or(|p| p < key),
            "context_packets_selection_order",
        )?;
        prior = Some(key);
        require(
            source["access"] == "allowed",
            "context_packets_source_denied_or_unknown",
        )?;
        require(
            source["state"] == "current",
            "context_packets_source_stale_or_unknown",
        )?;
        require(
            array(&source["audiences"])?.contains(&request["purpose"]),
            "context_packets_role_isolation",
        )?;
        require(
            !array(&catalog["exclusions"])?
                .iter()
                .any(|e| e["source_ref"] == source["source_ref"]),
            "context_packets_excluded_source",
        )?;
        ranges(&selection["ranges"], uint(&source["bytes"])?)?;
        selected.push((selection, source));
    }
    let full = |reference: &Value| -> Result<()> {
        let (selection, source) = selected
            .iter()
            .find(|(_, s)| s["source_ref"] == *reference)
            .ok_or(crate::Error("context_packets_missing_required_source"))?;
        require(
            selection["ranges"] == json!([{"start":0,"end":source["bytes"]}]),
            "context_packets_required_source_sliced",
        )
    };
    for kind in REQUIREMENTS {
        for reference in array(&catalog["requirements"][kind])? {
            full(reference)?;
        }
    }
    // Selected instructions cannot be mislabeled as optional and sliced away.
    for (_, source) in &selected {
        if let Some(kind) = requirement_kind(text(&source["classification"])?) {
            require(
                array(&catalog["requirements"][kind])?.contains(&source["source_ref"]),
                "context_packets_unlisted_instruction",
            )?;
        }
    }
    match text(&request["purpose"])? {
        "verify" => {
            require(
                !catalog["candidate_ref"].is_null()
                    && !catalog["independence"].is_null()
                    && !array(&catalog["requirements"]["evidence"])?.is_empty()
                    && !array(&catalog["requirements"]["dependencies"])?.is_empty()
                    && array(&catalog["contributor_refs"])?.is_empty(),
                "context_packets_verifier_inputs",
            )?;
            full(&catalog["candidate_ref"])?;
            require(
                find(sources, &catalog["candidate_ref"])?["classification"] == "candidate",
                "context_packets_candidate_class",
            )?;
            let independence = &catalog["independence"];
            require(
                independence["fresh_context"] == true
                    && !array(&independence["producer_attempt_ids"])?
                        .contains(&request["caller"]["attempt_id"]),
                "context_packets_verifier_separation",
            )?;
            for evidence in array(&catalog["requirements"]["evidence"])? {
                require(
                    evidence["sha256"] != catalog["candidate_ref"]["sha256"],
                    "context_packets_verifier_evidence",
                )?;
            }
        }
        "compose" => {
            require(
                catalog["candidate_ref"].is_null()
                    && catalog["independence"].is_null()
                    && !array(&catalog["contributor_refs"])?.is_empty(),
                "context_packets_composer_inputs",
            )?;
            for (_, source) in &selected {
                if source["classification"] == "contribution" {
                    require(
                        array(&catalog["contributor_refs"])?.contains(&source["source_ref"]),
                        "context_packets_unfrozen_contribution",
                    )?;
                }
            }
            for reference in array(&catalog["contributor_refs"])? {
                full(reference)?;
                require(
                    find(sources, reference)?["classification"] == "contribution",
                    "context_packets_contributor_class",
                )?;
            }
        }
        _ => require(
            catalog["candidate_ref"].is_null()
                && catalog["independence"].is_null()
                && array(&catalog["contributor_refs"])?.is_empty(),
            "context_packets_foreign_role_inputs",
        )?,
    }
    let roots = array(&catalog["roots"])?;
    let mut manifest = Vec::new();
    let mut context_sources = Vec::new();
    let mut files = Vec::new();
    let mut reads = Vec::new();
    let mut total = 0;
    for (selection, source) in &selected {
        let root = text(&roots[uint(&source["root_index"])? as usize])?;
        let file = read::selected(root, text(&source["path"])?, 1_048_576)?;
        total += file.bytes.len();
        require(total <= 8 * 1_048_576, "context_packets_source_limit")?;
        require(
            file.bytes.len() as u64 == uint(&source["bytes"])?
                && codec::bytes_hash(&file.bytes) == source["source_ref"]["sha256"],
            "context_packets_source_drift",
        )?;
        let mut chunks = Vec::new();
        let mut slices = Vec::new();
        for range in array(&selection["ranges"])? {
            let start = uint(&range["start"])? as usize;
            let end = uint(&range["end"])? as usize;
            let bytes = &file.bytes[start..end];
            let utf8 = std::str::from_utf8(bytes)
                .map_err(|_| crate::Error("context_packets_utf8_range"))?;
            let hash = codec::bytes_hash(bytes);
            slices.push(json!({"start":start,"end":end,"sha256":hash}));
            chunks.push(json!({"start":start,"end":end,"sha256":hash,"utf8":utf8}));
        }
        manifest.push(json!({"source":source,"root_identity":file.root_identity,
            "file_identity":file.file_identity,"ranges":slices}));
        context_sources.push(json!({"source":source,"ranges":chunks}));
        files.push(
            json!({"root_index":source["root_index"],"path":source["path"],
            "bytes":source["bytes"],"sha256":source["source_ref"]["sha256"]}),
        );
        reads.push((root, text(&source["path"])?, file));
    }
    if request["purpose"] == "verify" {
        let candidate_index = selected
            .iter()
            .position(|(_, s)| s["source_ref"] == catalog["candidate_ref"])
            .unwrap();
        for reference in array(&catalog["requirements"]["evidence"])? {
            let index = selected
                .iter()
                .position(|(_, s)| s["source_ref"] == *reference)
                .unwrap();
            require(
                reads[index].2.file_identity != reads[candidate_index].2.file_identity,
                "context_packets_verifier_evidence",
            )?;
        }
    }
    let inputs = json!({"files":files});
    wire::inputs(&inputs, &catalog["roots"])?;
    let mut context = json!({"contract":CONTRACT,"caller":request["caller"],
        "assignment_revision":request["assignment_revision"],"purpose":request["purpose"],
        "question":request["question"],"requested_actions":request["requested_actions"],"sources":context_sources});
    for key in [
        "requirements",
        "candidate_ref",
        "contributor_refs",
        "exclusions",
        "independence",
        "roots",
        "action_ceiling",
    ] {
        context[key] = catalog[key].clone();
    }
    let bytes = codec::canonical(&context)?;
    require(bytes.len() <= 65536, "context_packets_context_limit")?;
    // No partial result survives source or root replacement during selection.
    before_recheck()?;
    for (root, path, before) in reads {
        let after = read::selected(root, path, 1_048_576)?;
        require(
            before == after,
            "context_packets_source_changed_during_resolve",
        )?;
    }
    let current = authority.select(&request["caller"], uint(&request["assignment_revision"])?)?;
    catalog_schema(&current)?;
    require(
        current == catalog,
        "context_packets_catalog_changed_during_resolve",
    )?;
    Ok(
        json!({"request":request,"requirements":catalog["requirements"],
        "candidate_ref":catalog["candidate_ref"],"contributor_refs":catalog["contributor_refs"],
        "exclusions":catalog["exclusions"],"independence":catalog["independence"],
        "roots":catalog["roots"],"action_ceiling":catalog["action_ceiling"],"manifest":manifest,
        "inputs_sha256":codec::structured_hash("inputs", &inputs)?,"inputs":inputs,
        "context_sha256":codec::bytes_hash(&bytes),"context_utf8":String::from_utf8(bytes).unwrap()}),
    )
}

#[cfg(test)]
mod tests;
