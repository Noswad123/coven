use crate::storage::Delivery;
use serde::{Deserialize, Serialize};
use serde_json::Value;

fn required<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(d)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExactRef {
    pub id: String,
    pub sha256: String,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Caller {
    pub authority_id: String,
    pub run_id: String,
    pub assignment_id: String,
    pub attempt_id: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub caller: Caller,
    pub assignment_revision: u64,
    pub ticket_ref: ExactRef,
    pub scope_ref: ExactRef,
    pub context_ref: ExactRef,
    pub inputs_ref: ExactRef,
    pub source_manifest_ref: ExactRef,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceBinding {
    pub workspace_id: String,
    pub epoch_id: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SummaryPolicy {
    pub trigger: String,
    pub renderer: String,
    pub max_report_bytes: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Destination {
    Manual,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub batch_id: String,
    pub coordination_authority_id: String,
    pub workspace_binding: WorkspaceBinding,
    pub run_id: String,
    pub selections: Vec<Selection>,
    pub summary_policy: SummaryPolicy,
    pub destination: Destination,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimedStatus {
    Submitted,
    Partial,
    Blocked,
    Failed,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    Passed,
    Failed,
    NotRun,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckClaim {
    pub name: String,
    pub claimed_outcome: CheckOutcome,
    pub evidence_refs: Vec<ExactRef>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Body {
    pub claimed_status: ClaimedStatus,
    pub summary: String,
    pub reported_checks: Vec<CheckClaim>,
    pub blockers: Vec<String>,
    pub next_gate: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publication {
    pub batch_ref: ExactRef,
    pub caller: Caller,
    pub assignment_revision: u64,
    pub source_manifest_ref: ExactRef,
    pub publication_id: String,
    #[serde(deserialize_with = "required")]
    pub supersedes_ref: Option<ExactRef>,
    pub body: Body,
    pub evidence_refs: Vec<ExactRef>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactOutcome {
    Resolved(Vec<u8>),
    Missing,
    Denied,
    Mismatch,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionOutcome {
    Resolved,
    Missing,
    Denied,
    Mismatch,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactResolution {
    #[serde(rename = "ref")]
    pub reference: ExactRef,
    pub outcome: ResolutionOutcome,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedArtifact {
    #[serde(rename = "ref")]
    pub reference: ExactRef,
    pub bytes: Vec<u8>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceOutcome {
    Current,
    Missing,
    Denied,
    Mismatch,
    Unestablished,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceClass {
    ControllerAsserted,
    Fixture,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceResolution {
    pub source_manifest_ref: ExactRef,
    pub outcome: SourceOutcome,
    pub evidence_class: SourceClass,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Binding {
    Matching,
    Missing,
    Drifted,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectedRow {
    pub selection: Selection,
    pub binding: Binding,
    #[serde(deserialize_with = "required")]
    pub assignment: Option<Value>,
    #[serde(deserialize_with = "required")]
    pub publication_ref: Option<ExactRef>,
    #[serde(deserialize_with = "required")]
    pub publication: Option<Publication>,
    pub evidence: Vec<ArtifactResolution>,
    pub source: SourceResolution,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Basis {
    pub batch_ref: ExactRef,
    pub summary_policy: SummaryPolicy,
    #[serde(deserialize_with = "required")]
    pub run: Option<Value>,
    pub rows: Vec<SelectedRow>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub contract: String,
    pub batch_ref: ExactRef,
    pub basis_sha256: String,
    pub logical_summary_key: String,
    pub basis: Basis,
    pub summary_utf8: String,
    pub native_qualified: bool,
    pub automatic_delivery_supported: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preview {
    pub contract: String,
    pub batch_ref: ExactRef,
    pub basis_sha256: String,
    pub logical_summary_key: String,
    pub report: Report,
    pub artifacts: Vec<RetainedArtifact>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MutationReceipt {
    pub contract: String,
    pub authority_id: String,
    pub request_id: String,
    pub request_sha256: String,
    pub revision: usize,
    pub outcome: String,
    #[serde(deserialize_with = "required")]
    pub reason: Option<String>,
    #[serde(deserialize_with = "required")]
    pub record_ref: Option<ExactRef>,
}
#[derive(Debug)]
pub struct MutationReport {
    pub receipt: MutationReceipt,
    pub durability: Delivery,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryBinding {
    pub batch_ref: ExactRef,
    pub report_ref: ExactRef,
    pub destination_ref: ExactRef,
    pub delivery_key: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Wakeup {
    Unestablished,
    Scheduled,
    Observed,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixtureReceipt {
    pub kind: String,
    pub delivery_key: String,
    pub report_ref: ExactRef,
    pub destination_ref: ExactRef,
    pub receipt_id: String,
    pub message_ref: ExactRef,
    pub message_acceptance: String,
    pub parent_wakeup: Wakeup,
    #[serde(deserialize_with = "required")]
    pub user_summary_ref: Option<ExactRef>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    UnsupportedManual,
    NotAttempted,
    Delivered,
    Rejected,
    Unknown,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Outcome {
    pub state: DeliveryState,
    #[serde(deserialize_with = "required")]
    pub receipt: Option<FixtureReceipt>,
    pub artifacts: Vec<RetainedArtifact>,
}
#[derive(Debug)]
pub struct ServiceReport {
    pub record_ref: ExactRef,
    pub durability: Delivery,
}
#[derive(Debug)]
pub struct ClaimReport {
    pub publication: ServiceReport,
    pub permit: Option<super::DispatchPermit>,
}
