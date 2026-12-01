use super::*;

pub(super) const REQUIREMENTS: [&str; 6] = [
    "rules",
    "contracts",
    "criteria",
    "dependencies",
    "decisions",
    "evidence",
];
const PURPOSES: &str = "compose contribute investigate orchestrate verify";

pub(super) fn fields(v: &Value, names: &str) -> Result<()> {
    let o = v
        .as_object()
        .ok_or(crate::Error("context_packets_object_required"))?;
    require(
        o.len() == names.split_whitespace().count()
            && names.split_whitespace().all(|k| o.contains_key(k)),
        "context_packets_closed_schema",
    )
}
pub(super) fn text(v: &Value) -> Result<&str> {
    v.as_str()
        .ok_or(crate::Error("context_packets_string_required"))
}
pub(super) fn uint(v: &Value) -> Result<u64> {
    v.as_u64()
        .filter(|n| *n <= 9_007_199_254_740_991)
        .ok_or(crate::Error("context_packets_uint_required"))
}
pub(super) fn array(v: &Value) -> Result<&Vec<Value>> {
    v.as_array()
        .ok_or(crate::Error("context_packets_array_required"))
}
fn choice(v: &Value, choices: &str) -> Result<()> {
    require(
        choices.split_whitespace().any(|c| v == c),
        "context_packets_enum",
    )
}
fn id(v: &Value) -> Result<()> {
    let s = text(v)?;
    require(
        !s.is_empty() && s.len() <= 128 && s.is_ascii(),
        "context_packets_id",
    )
}
fn nonempty(v: &Value) -> Result<()> {
    let s = text(v)?;
    require(
        !s.trim().is_empty() && s.len() <= 8192,
        "context_packets_text_limit",
    )
}
fn reference(v: &Value) -> Result<()> {
    fields(v, "id sha256")?;
    id(&v["id"])?;
    let hash = text(&v["sha256"])?;
    require(
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "context_packets_digest",
    )
}
fn refs(v: &Value) -> Result<()> {
    let a = array(v)?;
    require(a.len() <= 256, "context_packets_ref_limit")?;
    for r in a {
        reference(r)?;
    }
    require(
        a.windows(2)
            .all(|w| w[0]["id"].as_str() < w[1]["id"].as_str()),
        "context_packets_ref_order",
    )
}
fn strings(v: &Value, choices: &str) -> Result<()> {
    let a = array(v)?;
    for s in a {
        choice(s, choices)?;
    }
    require(
        a.windows(2).all(|w| w[0].as_str() < w[1].as_str()),
        "context_packets_string_order",
    )
}
pub(super) fn path(s: &str) -> Result<()> {
    require(
        !s.is_empty()
            && s.len() <= 4096
            && !s.contains('\\')
            && !s
                .chars()
                .any(|c| c <= '\u{1f}' || ('\u{7f}'..='\u{9f}').contains(&c))
            && s.split('/').count() <= 128
            && s.split('/').all(|c| !c.is_empty() && c != "." && c != ".."),
        "context_packets_path",
    )
}
pub(super) fn ranges(v: &Value, bytes: u64) -> Result<()> {
    let a = array(v)?;
    require(
        !a.is_empty() && a.len() <= 256,
        "context_packets_range_limit",
    )?;
    let mut end = None;
    for r in a {
        fields(r, "start end")?;
        let start = uint(&r["start"])?;
        let next = uint(&r["end"])?;
        require(
            next <= bytes
                && (start < next || bytes == 0 && a.len() == 1 && start == 0 && next == 0)
                && end.is_none_or(|e| e <= start),
            "context_packets_range",
        )?;
        end = Some(next);
    }
    Ok(())
}
pub(super) fn request_schema(v: &Value) -> Result<()> {
    fields(
        v,
        "contract caller assignment_revision purpose question requested_actions selections",
    )?;
    require(v["contract"] == CONTRACT, "context_packets_contract")?;
    wire::caller(&v["caller"])?;
    uint(&v["assignment_revision"])?;
    choice(&v["purpose"], PURPOSES)?;
    nonempty(&v["question"])?;
    strings(&v["requested_actions"], "read_file search_files")?;
    let a = array(&v["selections"])?;
    require(a.len() <= 256, "context_packets_files_limit")?;
    for s in a {
        fields(s, "source_ref ranges")?;
        reference(&s["source_ref"])?;
        let ranges = array(&s["ranges"])?;
        require(
            !ranges.is_empty() && ranges.len() <= 256,
            "context_packets_range_limit",
        )?;
        for r in ranges {
            fields(r, "start end")?;
            uint(&r["start"])?;
            uint(&r["end"])?;
        }
    }
    Ok(())
}
pub(super) fn find<'a>(sources: &'a [Value], reference: &Value) -> Result<&'a Value> {
    sources
        .iter()
        .find(|s| s["source_ref"] == *reference)
        .ok_or(crate::Error("context_packets_unknown_or_stale_ref"))
}
pub(super) fn requirement_kind(class: &str) -> Option<&'static str> {
    match class {
        "rule" => Some("rules"),
        "accepted_contract" => Some("contracts"),
        "requirement" => Some("criteria"),
        "dependency" => Some("dependencies"),
        "decision" => Some("decisions"),
        "evidence" => Some("evidence"),
        _ => None,
    }
}
pub(super) fn catalog_schema(v: &Value) -> Result<()> {
    require(
        codec::canonical(v)?.len() <= codec::MAX_BYTES,
        "context_packets_catalog_limit",
    )?;
    // Re-enter the bounded decoder to enforce depth for injected JSON values too.
    codec::decode(&codec::canonical(v)?)?;
    fields(
        v,
        "contract caller assignment_revision roots action_ceiling sources requirements candidate_ref contributor_refs exclusions independence",
    )?;
    require(v["contract"] == CONTRACT, "context_packets_contract")?;
    wire::caller(&v["caller"])?;
    uint(&v["assignment_revision"])?;
    wire::roots(&v["roots"])?;
    for root in array(&v["roots"])? {
        path(&text(root)?[1..])?;
    }
    strings(&v["action_ceiling"], "read_file search_files")?;
    let sources = array(&v["sources"])?;
    require(sources.len() <= 256, "context_packets_files_limit")?;
    let mut ids = std::collections::BTreeSet::new();
    let mut files = Vec::new();
    for source in sources {
        fields(
            source,
            "source_ref root_index path bytes classification applicability_ref access state audiences",
        )?;
        reference(&source["source_ref"])?;
        require(
            ids.insert(text(&source["source_ref"]["id"])?),
            "context_packets_duplicate_source_id",
        )?;
        path(text(&source["path"])?)?;
        choice(
            &source["classification"],
            "rule accepted_contract requirement dependency decision candidate contribution evidence background proposal",
        )?;
        if source["applicability_ref"].is_null() {
            require(
                !matches!(
                    text(&source["classification"])?,
                    "rule" | "accepted_contract" | "requirement" | "decision"
                ),
                "context_packets_missing_applicability",
            )?;
        } else {
            reference(&source["applicability_ref"])?;
        }
        choice(&source["access"], "allowed denied unknown")?;
        choice(&source["state"], "current stale superseded unknown")?;
        strings(&source["audiences"], PURPOSES)?;
        files.push(json!({"root_index":source["root_index"],"path":source["path"],"bytes":source["bytes"],"sha256":source["source_ref"]["sha256"]}));
    }
    wire::inputs(&json!({"files":files}), &v["roots"])?;
    fields(
        &v["requirements"],
        "rules contracts criteria dependencies decisions evidence",
    )?;
    for kind in REQUIREMENTS {
        refs(&v["requirements"][kind])?;
        if matches!(kind, "rules" | "contracts" | "criteria") {
            require(
                !array(&v["requirements"][kind])?.is_empty(),
                "context_packets_incomplete_mandatory_set",
            )?;
        }
        for r in array(&v["requirements"][kind])? {
            let source = find(sources, r)?;
            require(
                requirement_kind(text(&source["classification"])?) == Some(kind),
                "context_packets_requirement_class",
            )?;
        }
    }
    if !v["candidate_ref"].is_null() {
        reference(&v["candidate_ref"])?;
        find(sources, &v["candidate_ref"])?;
    }
    refs(&v["contributor_refs"])?;
    for r in array(&v["contributor_refs"])? {
        find(sources, r)?;
    }
    let exclusions = array(&v["exclusions"])?;
    require(exclusions.len() <= 256, "context_packets_ref_limit")?;
    let mut excluded = Vec::new();
    for e in exclusions {
        fields(e, "source_ref reason")?;
        nonempty(&e["reason"])?;
        excluded.push(e["source_ref"].clone());
        for kind in REQUIREMENTS {
            require(
                !array(&v["requirements"][kind])?.contains(&e["source_ref"]),
                "context_packets_excluded_requirement",
            )?;
        }
    }
    refs(&Value::Array(excluded))?;
    if !v["independence"].is_null() {
        let i = &v["independence"];
        fields(i, "fresh_context producer_attempt_ids")?;
        require(i["fresh_context"].is_boolean(), "context_packets_bool")?;
        let a = array(&i["producer_attempt_ids"])?;
        require(
            !a.is_empty() && a.len() <= 256,
            "context_packets_producer_limit",
        )?;
        for s in a {
            id(s)?;
        }
        require(
            a.windows(2).all(|w| w[0].as_str() < w[1].as_str()),
            "context_packets_string_order",
        )?;
    }
    Ok(())
}
