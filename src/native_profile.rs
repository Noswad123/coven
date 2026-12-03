//! Private, host-provisioned profile and read-only evidence capabilities.
//! No serialized data, fixture receiver, or worker label is a trust constructor.
// These crate-only provisioning seams intentionally have no production caller yet.
#![allow(dead_code)]
#[cfg(target_os = "linux")]
pub(crate) mod native_read;
pub(crate) mod trust;
mod verifier;

pub use trust::{FileIdentity, Mode, NativeProfile, ProfileData, StoreBinding};
pub use verifier::{NativeVerifier, ProofSelector, VerifiedNativeEvidence};

use crate::{Result, error::require};
use serde_json::Value;

const CONTRACT: &str = "coven.coordination-native.v1";
const RESULT_READ: &str = "djinn.worker-result-read.v1";

fn fields(v: &Value, names: &str) -> Result<()> {
    let o = v.as_object().ok_or(crate::Error("native_profile_schema"))?;
    require(
        o.len() == names.split_whitespace().count()
            && names.split_whitespace().all(|k| o.contains_key(k)),
        "native_profile_schema",
    )
}

fn reference(kind: &str, data: &Value) -> Result<Value> {
    use sha2::{Digest, Sha256};
    require(
        matches!(kind, "profile" | "proof-key"),
        "native_profile_domain",
    )?;
    let mut hash = Sha256::new();
    hash.update(format!("{CONTRACT}/{kind}\n"));
    hash.update(crate::coordination::codec::canonical(data)?);
    let digest = format!("{:x}", hash.finalize());
    Ok(serde_json::json!({"id":digest,"sha256":digest}))
}

#[cfg(test)]
mod tests;
