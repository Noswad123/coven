//! Bounded native coordination metadata, never an execution permit.
//! Provisioning is intentionally restricted to trusted in-crate host wiring.
#![allow(dead_code)]
mod authority_callbacks;
pub(crate) mod authority_domain;
#[cfg(all(test, unix))]
pub(crate) mod bootstrap_transport;
#[cfg(all(test, target_os = "linux"))]
mod capture_actor_constructor;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod captured_sources;
mod controller;
#[cfg(unix)]
mod directory;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod group_completion;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod host_import;
#[cfg(all(test, unix))]
pub(crate) use directory::DirectoryTransfer;
#[cfg(all(test, unix))]
pub(crate) use directory::EnrolledJournalDirectory;
#[cfg(all(test, unix))]
pub(crate) use directory::controlled_directory_fds;
#[cfg(all(test, unix))]
pub(crate) use directory::controlled_directory_profile;
#[cfg(all(test, target_os = "linux"))]
mod historical_read_context;
mod imports;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod linked_history_context;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod local_checkpoint;
#[cfg(all(test, target_os = "linux"))]
mod positive_inventory;
#[cfg(all(test, target_os = "linux"))]
mod positive_publisher;
mod projection;
mod reducer;
#[cfg(all(test, unix))]
mod replace_inventory_verifier;
mod responses;
mod semantics;
mod store;
mod trust;
pub mod types;

#[allow(unused_imports)]
pub(crate) use controller::{
    ConsentBinding, ConsentGeneration, ConsentIdentity, ConsentSnapshot, ControllerProjection,
    ControllerSelectionGeneration, ControllerSelectionRevocation, ControllerSelectionSnapshot,
    ControllerSemanticContext, CurrentEffect, EffectBudget, LinkedSelectionBinding,
    LinkedSelectionMode, LinkedSelectionProof, LinkedSelectionScope, NativeSettlementProof,
    SelectionBinding, SemanticApproval, SemanticClock, SemanticGeneration, SemanticIdentity,
    SemanticRevocation, SemanticSelectionBinding, SemanticSnapshot, SettlementClaim,
    validate_selection_data,
};
pub(crate) use store::reporting_snapshot_with_guard;
pub use store::{NativeCoordination, lookup, progress, progress_with_guard};
pub(crate) use trust::SemanticAuthorization;
pub use trust::{
    TrustedContributionReview, TrustedCoordinationCaller, TrustedHumanDecision,
    TrustedIndependentReview, TrustedRunOwner,
};
pub(crate) use types::KReportingSnapshot;
pub use types::{Error, MutationReport, Request};

use crate::{coordination::codec, error::require, native_delivery::wire::ExactRef};
use serde::Serialize;

pub const CONTRACT: &str = "coven.coordination-native.v1";
const SAFE: u64 = 9_007_199_254_740_991;
const MIB: usize = 1_048_576;
const LIMIT: usize = 256 * 1024;

#[derive(Clone, Copy)]
enum Domain {
    Request,
    Receipt,
    Record,
    Frame,
    SourceCheck,
    Effect,
    ProofKey,
}
fn reference<T: Serialize>(kind: Domain, data: &T) -> crate::Result<ExactRef> {
    use sha2::{Digest, Sha256};
    let name = match kind {
        Domain::Request => "request",
        Domain::Receipt => "receipt",
        Domain::Record => "record",
        Domain::Frame => "frame",
        Domain::SourceCheck => "source-check",
        Domain::Effect => "effect",
        Domain::ProofKey => "proof-key",
    };
    let mut h = Sha256::new();
    h.update(format!("{CONTRACT}/{name}\n"));
    h.update(encode(data)?);
    let sha256 = format!("{:x}", h.finalize());
    Ok(ExactRef {
        id: sha256.clone(),
        sha256,
    })
}
fn encode<T: Serialize>(data: &T) -> crate::Result<Vec<u8>> {
    codec::canonical(&serde_json::to_value(data)?)
}
fn c_hash<T: Serialize>(
    domain: crate::native_delivery::ReportingDomain,
    data: &T,
) -> crate::Result<String> {
    crate::native_delivery::structured_hash(
        crate::native_delivery::Domain::Reporting(domain),
        &serde_json::to_value(data)?,
    )
}
fn decode<T: serde::de::DeserializeOwned>(raw: &[u8]) -> crate::Result<T> {
    require(raw.len() <= LIMIT, "schema_invalid")?;
    Ok(serde_json::from_value(crate::native_delivery::parse_json(
        raw,
    )?)?)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use tests::controlled_witness_backend;
#[cfg(test)]
pub(crate) use tests::{ReportingClock, with_reporting_fixture, with_reporting_temporal_fixture};
