//! Host-selected source capabilities and generic immutable raw artifacts.
//! No JSON constructor, native execution, provenance, consumption or acceptance grant.
// Provisioning is intentionally in-crate until the actual host policy is wired.
#![allow(dead_code)]
pub(crate) mod artifacts;
pub(crate) mod selection;

pub use artifacts::{ArtifactStore, RawArtifact};
pub use selection::{ResolvedSources, SourceCheck, SourceResolver};

use crate::native_delivery::wire::ExactRef;
use crate::{Result, coordination::codec, error::require};
use serde_json::{Value, json};

const SAFE: u64 = 9_007_199_254_740_991;
const MIB: usize = 1_048_576;
const K: &str = "coven.coordination-native.v1";

fn reference(kind: &str, value: &Value) -> Result<ExactRef> {
    use sha2::{Digest, Sha256};
    require(
        matches!(kind, "source-manifest" | "source-check"),
        "native_sources_domain",
    )?;
    let mut hash = Sha256::new();
    hash.update(format!("{K}/{kind}\n"));
    hash.update(codec::canonical(value)?);
    let sha256 = format!("{:x}", hash.finalize());
    Ok(ExactRef {
        id: sha256.clone(),
        sha256,
    })
}
fn raw_ref(bytes: &[u8]) -> ExactRef {
    let sha256 = codec::bytes_hash(bytes);
    ExactRef {
        id: sha256.clone(),
        sha256,
    }
}
fn exact(r: &ExactRef) -> Result<()> {
    require(
        !r.id.is_empty()
            && r.id.len() <= 128
            && r.id.is_ascii()
            && r.sha256.len() == 64
            && r.sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "native_sources_reference",
    )
}

#[cfg(test)]
mod tests;
