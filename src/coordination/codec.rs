//! The pilot JSON profile is intentionally narrower than legacy Coven JSON.
use crate::{Result, error::require, strict_json};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const MAX_BYTES: usize = 1_048_576;
pub const CONTRACT: &str = "coven-djinn-pilot.v1";

pub fn decode(raw: &[u8]) -> Result<Value> {
    require(raw.len() <= MAX_BYTES, "coordination_size_limit")?;
    let value = strict_json::decode(raw)?;
    profile(&value)?;
    Ok(value)
}
fn profile(value: &Value) -> Result<()> {
    match value {
        Value::Number(n) => require(
            n.as_u64().is_some_and(|n| n <= 9_007_199_254_740_991),
            "coordination_unsigned_safe_integer_required",
        ),
        Value::Array(a) => a.iter().try_for_each(profile),
        Value::Object(o) => {
            for (key, v) in o {
                require(key.is_ascii(), "coordination_ascii_keys_required")?;
                profile(v)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}
pub fn canonical(value: &Value) -> Result<Vec<u8>> {
    profile(value)?;
    fn sorted(v: &Value) -> Value {
        match v {
            Value::Object(o) => {
                let mut keys: Vec<_> = o.keys().collect();
                keys.sort();
                Value::Object(
                    keys.into_iter()
                        .map(|k| (k.clone(), sorted(&o[k])))
                        .collect(),
                )
            }
            Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
            _ => v.clone(),
        }
    }
    Ok(serde_json::to_vec(&sorted(value))?)
}
pub fn bytes_hash(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}
pub fn structured_hash(kind: &str, value: &Value) -> Result<String> {
    require(
        matches!(
            kind,
            "reserve"
                | "policy"
                | "inputs"
                | "admit"
                | "cancel"
                | "receipt"
                | "coordination"
                | "seal"
        ),
        "coordination_hash_domain",
    )?;
    let mut hash = Sha256::new();
    hash.update(format!("{CONTRACT}/{kind}\n").as_bytes());
    hash.update(canonical(value)?);
    Ok(format!("{:x}", hash.finalize()))
}
pub(super) fn fields(v: &Value, names: &str) -> Result<()> {
    let o = v
        .as_object()
        .ok_or(crate::Error("coordination_object_required"))?;
    require(
        o.len() == names.split_whitespace().count()
            && names.split_whitespace().all(|k| o.contains_key(k)),
        "coordination_closed_schema",
    )
}
pub(super) fn text(v: &Value) -> Result<&str> {
    v.as_str()
        .ok_or(crate::Error("coordination_string_required"))
}
pub(super) fn id(v: &Value) -> Result<&str> {
    let s = text(v)?;
    require(
        !s.is_empty() && s.len() <= 128 && s.is_ascii(),
        "coordination_invalid_id",
    )?;
    Ok(s)
}
pub(super) fn uint(v: &Value) -> Result<u64> {
    v.as_u64()
        .filter(|n| *n <= 9_007_199_254_740_991)
        .ok_or(crate::Error("coordination_uint_required"))
}
pub(super) fn digest(v: &Value) -> Result<&str> {
    let s = text(v)?;
    require(
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "coordination_invalid_digest",
    )?;
    Ok(s)
}
pub(super) fn exact_ref(v: &Value) -> Result<()> {
    fields(v, "id sha256")?;
    id(&v["id"])?;
    digest(&v["sha256"])?;
    Ok(())
}
pub(super) fn nullable_ref(v: &Value) -> Result<()> {
    if v.is_null() { Ok(()) } else { exact_ref(v) }
}
pub(super) fn choice(v: &Value, choices: &str) -> Result<()> {
    require(
        choices.split_whitespace().any(|c| v == c),
        "coordination_invalid_enum",
    )
}
pub(super) fn list(v: &Value) -> Result<&Vec<Value>> {
    v.as_array()
        .ok_or(crate::Error("coordination_array_required"))
}
pub(super) fn sorted_ids(v: &Value) -> Result<()> {
    let a = list(v)?;
    for item in a {
        id(item)?;
    }
    require(
        a.windows(2).all(|w| w[0].as_str() < w[1].as_str()),
        "coordination_sorted_unique_required",
    )
}
