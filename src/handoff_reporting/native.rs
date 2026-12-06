//! Native reporting is separate from manual/fixture v1. Wire DTOs are not proof.
//! Production enrollment remains unavailable; no ordinary prompt fallback exists.
//! The private durable journal issues live-only one-shot permits. Historical
//! replay and recovery return data, never dispatch authority.
#![allow(dead_code)]
#[cfg(unix)]
mod bounds;
#[cfg(unix)]
mod controller;
#[cfg(unix)]
mod journal;
#[cfg(unix)]
mod release;
mod report;
mod schema;
#[cfg(unix)]
mod service;
#[cfg(unix)]
mod transport;
pub mod types;

pub use report::derive_report;
#[cfg(test)]
pub(crate) use report::derive_snapshot;
pub use types::*;

#[cfg(unix)]
#[allow(unused_imports)]
pub(crate) use controller::ControllerReporting;

use crate::{Result, error::require, native_delivery as n};
use serde::Serialize;

pub const CONTRACT: &str = "coven.handoff-report-journal.v1";
const MIB: usize = 1_048_576;
const SAFE: u64 = 9_007_199_254_740_991;
const DIRECTORY: &str = "state/handoff-report-journal-v1";

#[derive(Clone, Copy)]
enum Domain {
    Request,
    Receipt,
    Record,
    Frame,
    Intent,
    Claim,
    Evidence,
}
fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    n::canonical_json(&serde_json::to_value(value)?)
}
fn reference<T: Serialize>(domain: Domain, value: &T) -> Result<n::wire::ExactRef> {
    let kind = match domain {
        Domain::Request => "request",
        Domain::Receipt => "receipt",
        Domain::Record => "record",
        Domain::Frame => "frame",
        Domain::Intent => "intent",
        Domain::Claim => "claim",
        Domain::Evidence => "evidence",
    };
    let mut bytes = format!("{CONTRACT}/{kind}\n").into_bytes();
    bytes.extend(encode(value)?);
    let sha256 = n::raw_sha256(&bytes);
    Ok(n::wire::ExactRef {
        id: sha256.clone(),
        sha256,
    })
}
fn n_hash<T: Serialize>(domain: n::DeliveryDomain, value: &T) -> Result<String> {
    n::structured_hash(n::Domain::Delivery(domain), &serde_json::to_value(value)?)
}
fn c_hash<T: Serialize>(domain: n::ReportingDomain, value: &T) -> Result<String> {
    n::structured_hash(n::Domain::Reporting(domain), &serde_json::to_value(value)?)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use transport::tests::run_temporal_fixture;
