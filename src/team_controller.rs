//! Bounded foreground-controller component. No operator registration or grants
//! can be constructed from the public request and plan data.
#![allow(dead_code)]
mod budget;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod group_admission;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod group_completion;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use journal::checkpoint_read;
#[cfg(unix)]
mod cleanup;
#[cfg(all(test, unix))]
mod controlled_producer;
#[cfg(unix)]
mod dispatcher;
#[cfg(all(test, unix))]
pub(crate) use dispatcher::qa_root as controlled_dispatcher_qa_root;
#[cfg(all(test, unix))]
pub(crate) use dispatcher::{
    CancelPort as QueuedCancelPort, Delegation as QueuedDelegation, Dispatcher,
    OriginalQueuedEnrollment, PreparedTeam, SettlementSource, TicketState,
};
#[cfg(all(test, unix))]
pub(crate) use fence_store::SelectedDomain;
#[cfg(all(test, unix))]
pub(crate) use host::TrustedRunSelection;
#[cfg(unix)]
mod effect;
#[cfg(unix)]
mod fence_store;
#[cfg(unix)]
mod host;
#[cfg(unix)]
mod journal;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod linked_history;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod local_checkpoint;
#[cfg(all(test, unix))]
pub(crate) mod measurement;
#[cfg(unix)]
mod publication;
#[cfg(unix)]
mod resource_join;
#[cfg(unix)]
mod run;
mod schema;
mod selection;
#[cfg(unix)]
mod settlement;
mod types;
#[cfg(unix)]
mod worker;
#[cfg(all(test, unix))]
pub(crate) use controlled_producer::SOURCE as CONTROLLED_PRODUCER_SOURCE;

pub use types::{
    HandleSelector, Limits, Operation, Plan, PlanSelector, Provider, Purpose, Request,
    RequestPayload, Role, RoleKeys,
};

use crate::{Result, error::require, native_delivery as n};
use n::wire::ExactRef;
use serde::Serialize;

pub const CONTRACT: &str = "coven.team-controller.v1";
const DIRECTORY: &str = "state/team-controller-v1";
const MIB: usize = 1_048_576;
const SAFE: u64 = 9_007_199_254_740_991;

#[derive(Clone, Copy)]
enum Domain {
    Plan,
    Request,
    Receipt,
    Checkpoint,
    Frame,
    Handle,
    Claim,
    Owner,
    Cleanup,
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    n::canonical_json(&serde_json::to_value(value)?)
}
fn reference(domain: Domain, value: &impl Serialize) -> Result<ExactRef> {
    Ok(reference_bytes(domain, &encode(value)?))
}
// Only canonical payload bytes already validated by a typed decoder enter here.
fn reference_bytes(domain: Domain, canonical: &[u8]) -> ExactRef {
    let name = match domain {
        Domain::Plan => "plan",
        Domain::Request => "request",
        Domain::Receipt => "receipt",
        Domain::Checkpoint => "checkpoint",
        Domain::Frame => "frame",
        Domain::Handle => "handle",
        Domain::Claim => "claim",
        Domain::Owner => "owner",
        Domain::Cleanup => "cleanup",
    };
    let mut bytes = format!("{CONTRACT}/{name}\n").into_bytes();
    bytes.extend(canonical);
    let sha256 = n::raw_sha256(&bytes);
    ExactRef {
        id: sha256.clone(),
        sha256,
    }
}

#[cfg(all(test, unix))]
mod tests;
#[cfg(all(test, target_os = "linux"))]
mod worker_tests;
#[cfg(all(test, unix))]
pub(crate) use effect::{
    CoordinationPort, ReaderDeadline, controlled_reader, controlled_reader_with_deadline,
    controlled_unenrolled_readers,
};
#[cfg(all(test, unix))]
pub(crate) fn exercise_native_claim(
    root: &std::path::Path,
    engine: &mut crate::coordination::native::NativeCoordination,
    query: crate::coordination::native::types::ProgressQuery,
    preparation: (&str, &ExactRef),
    reader: &ReaderDeadline,
    publication: Option<(std::fs::File, Vec<u8>)>,
    port: &mut dyn CoordinationPort,
) {
    tests::exercise_native_claim(root, engine, query, preparation, reader, publication, port)
}
#[cfg(all(test, unix))]
pub(crate) fn exercise_current_cancel(
    root: &std::path::Path,
    engine: &crate::coordination::native::NativeCoordination,
    query: crate::coordination::native::types::ProgressQuery,
    prepared_key: &str,
    prepared: &ExactRef,
) {
    tests::exercise_current_cancel(root, engine, query, prepared_key, prepared)
}
#[cfg(all(test, unix))]
pub(crate) use budget::ControlUnit;
#[cfg(all(test, unix))]
pub(crate) use host::AuthenticatedSelectionSeal;
#[cfg(all(test, unix))]
pub(crate) use host::receive_selected_domain;
#[cfg(all(test, unix))]
pub(crate) fn controlled_cleanup_bound() -> std::time::Duration {
    budget::cleanup_bound()
}
#[cfg(all(test, unix))]
pub(crate) use cleanup::OwnedReportLane;
#[cfg(all(test, unix))]
pub(crate) use host::{OwnedHostContext, protect_resource_fds};
#[cfg(all(test, unix))]
pub(crate) use resource_join::{
    ClosedOwnedScope, OwnedReportThread, ReportLaneClosed, ReportLaneScope,
};
#[cfg(all(test, unix))]
pub(crate) use run::{
    InputGate, Material, NativeInput, NormalInputs, NormalReporter, OperatorCommand, RunControl,
};
#[cfg(all(test, unix))]
pub(crate) use selection::{LinkedHistorySource, LinkedSelectionRequest, SelectedPlanLineage};
#[cfg(all(test, unix))]
pub(crate) use tests::exercise_linked_transition;
#[cfg(all(test, unix))]
pub(crate) use tests::normal::dispatcher_linked_history_snapshot;
#[cfg(all(test, unix))]
pub(crate) use tests::normal::exercise_dispatcher_final_callback;
#[cfg(all(test, unix))]
pub(crate) use tests::normal::exercise_owned_normal_measured;
#[cfg(all(test, unix))]
pub(crate) use tests::normal::exercise_owned_normal_selected_enrolled;
#[cfg(all(test, unix))]
pub(crate) use tests::normal::prepare_dispatcher_selection;
#[cfg(all(test, unix))]
pub(crate) use tests::normal::prepare_dispatcher_selection_with_linked;
#[cfg(all(test, unix))]
pub(crate) use tests::normal::{NormalSelection, exercise_owned_normal_selected};
#[cfg(all(test, unix))]
pub(crate) use tests::rework::controlled_retired_history_consumer;
#[cfg(all(test, unix))]
pub(crate) use tests::{controlled_native_entry, controlled_native_program, exercise_owned_normal};
