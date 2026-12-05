//! Closed retained data. Capability and live-owner types are deliberately absent.
use super::*;
use crate::coordination::native::types::Selection;
use crate::native_delivery::wire::{Caller, Workspace};
use serde::{Deserialize, Deserializer};

fn required<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    Option::deserialize(d)
}
macro_rules! data {
    ($visibility:vis $name:ident { $($(#[$attr:meta])* $field:ident: $ty:ty),* $(,)? }) => {
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        $visibility struct $name { $($(#[$attr])* pub $field: $ty),* }
    };
}
macro_rules! choices {
    ($visibility:vis $name:ident { $($v:ident),* $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all="snake_case")]
        $visibility enum $name { $($v),* }
    };
}
choices!(pub Purpose { Contribute, Compose, Verify });
choices!(pub Operation { Run, Stop, Reconcile });
choices!(pub(super) Phase { Starting, ComposerReserved, Contributing, InputReview, Composing, Verifying, AwaitingHuman, Stopping, Blocked, Stopped, Completed, Unknown });
choices!(pub(super) Reason { SchemaInvalid, UnsupportedContract, Unauthorized, KeyConflict, RevisionConflict, ClockRegression, BindingMismatch, AuthorityUnknown, AuthorityCorrupt, OwnerUnavailable, ProfileUnqualified, SourceBlocked, DependencyBlocked, ReviewBlocked, StorageLimit, StorageUncertain, NativeUnknown, Deadline, StopUnconfirmed, ReportingUnsupported });
choices!(pub(super) Outcome { Recorded, Rejected });
choices!(pub(super) Durability { Committed, DurabilityUncertain });
choices!(pub(super) ErrorOutcome { InvalidRequest, Conflict, Unknown });
choices!(pub(super) FramePhase { Stage, Confirm });
choices!(pub(super) Publication { Confirmed, Pending, Absent });
choices!(pub(super) LookupOutcome { Found, NotFound });
choices!(pub(super) OwnerState { Live, Lost, Unestablished });
choices!(pub(super) ClaimKind { Start, Reserve, Admit, Cancel });
choices!(pub(super) NativeOperation { Reserve, Admit, Cancel });
choices!(pub(super) OpState { Prepared, Claimed, Known, Withheld, Unknown });

data!(pub RoleKeys { reserve: String, admit: String, cancel: String });
data!(pub Provider {
    provider_id: String, model_id: String,
    #[serde(deserialize_with="required")] credential_ref: Option<ExactRef>
});
data!(pub Role {
    caller: Caller, purpose: Purpose, ticket_ref: ExactRef, ticket_revision: u64,
    scope_ref: ExactRef, task_ref: ExactRef, source_basis_ref: ExactRef,
    store_binding_ref: ExactRef, provider: Provider, execution_authority_ref: ExactRef, keys: RoleKeys
});
data!(pub Limits {
    batch_ms: u64, control_call_ms: u64, admit_wait_ms: u64, stop_wait_ms: u64,
    start_wait_ms: u64, max_parallel_contributors: u64, max_admissions: u64
});
data!(pub Plan {
    authority_id: String, run_id: String, workspace_binding: Workspace,
    coordination_authority_id: String, owner_ref: ExactRef, batch_ref: ExactRef,
    authorized_batch_vector_ref: ExactRef, selection_authority_ref: ExactRef,
    profile_ref: ExactRef, report_selection_ref: ExactRef, roles: Vec<Role>, limits: Limits
});
data!(pub PlanSelector { plan_ref: ExactRef });
data!(pub HandleSelector { handle_ref: ExactRef });
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestPayload {
    Run(PlanSelector),
    Handle(HandleSelector),
}
data!(pub Request {
    contract: String, authority_id: String, request_id: String,
    expected_revision: u64, at_unix_ms: u64, operation: Operation, payload: RequestPayload
});

data!(pub(super) Handle {
    contract: String, authority_id: String, run_id: String, plan_ref: ExactRef, owner_generation: String
});
data!(pub(super) Owner {
    handle_ref: ExactRef, host_binding_ref: ExactRef, start_claim_ref: ExactRef, ready_binding_sha256: String
});
data!(pub(super) CleanupScope {
    handle_ref: ExactRef, batch_ref: ExactRef, generation: String,
    cancellation_authority_ref: ExactRef, issued_at_unix_ms: u64, deadline_unix_ms: u64
});
data!(pub(super) RoleStateOp {
    operation: NativeOperation, request_id: String, request_ref: ExactRef, request_sha256: String,
    prepared_ref: ExactRef,
    #[serde(deserialize_with="required")] claim_ref: Option<ExactRef>,
    #[serde(deserialize_with="required")] receipt_ref: Option<ExactRef>, state: OpState
});
data!(pub(super) Operations {
    #[serde(deserialize_with="required")] reserve: Option<RoleStateOp>,
    #[serde(deserialize_with="required")] admit: Option<RoleStateOp>,
    #[serde(deserialize_with="required")] cancel: Option<RoleStateOp>
});
data!(pub(super) RoleState {
    caller: Caller, assignment_revision: u64,
    #[serde(deserialize_with="required")] selection: Option<Selection>, operations: Operations,
    #[serde(deserialize_with="required")] reservation_ref: Option<ExactRef>,
    #[serde(deserialize_with="required")] admission_ref: Option<ExactRef>,
    #[serde(deserialize_with="required")] seal_ref: Option<ExactRef>,
    #[serde(deserialize_with="required")] result_artifact_ref: Option<ExactRef>, evidence_refs: Vec<ExactRef>,
    #[serde(deserialize_with="required")] consumption_ref: Option<ExactRef>,
    #[serde(deserialize_with="required")] verification_ref: Option<ExactRef>,
    #[serde(deserialize_with="required")] human_decision_ref: Option<ExactRef>
});
data!(pub(super) Checkpoint {
    contract: String, authority_id: String, plan_ref: ExactRef,
    #[serde(deserialize_with="required")] handle_ref: Option<ExactRef>,
    #[serde(deserialize_with="required")] owner_ref: Option<ExactRef>, revision: u64, phase: Phase,
    started_at_unix_ms: u64, deadline_unix_ms: u64, stop_requested: bool, roles: Vec<RoleState>,
    #[serde(deserialize_with="required")] composition_vector_ref: Option<ExactRef>,
    report_intent_refs: Vec<ExactRef>, blockers: Vec<String>, next_gate: String
});
data!(pub(super) Claim {
    handle_ref: ExactRef,
    #[serde(deserialize_with="required")] cleanup_scope_ref: Option<ExactRef>, kind: ClaimKind,
    #[serde(deserialize_with="required")] caller: Option<Caller>, request_ref: ExactRef, request_sha256: String,
    profile_ref: ExactRef,
    #[serde(deserialize_with="required")] store_binding_ref: Option<ExactRef>,
    #[serde(deserialize_with="required")] assignment_revision: Option<u64>, secret_sha256: String
});
data!(pub(super) Receipt {
    contract: String, authority_id: String, request_id: String, request_sha256: String,
    revision: u64, outcome: Outcome,
    #[serde(deserialize_with="required")] reason: Option<Reason>,
    #[serde(deserialize_with="required")] checkpoint_ref: Option<ExactRef>
});
data!(pub(super) Error {
    contract: String,
    #[serde(deserialize_with="required")] authority_id: Option<String>,
    #[serde(deserialize_with="required")] request_id: Option<String>, outcome: ErrorOutcome, reason: Reason,
    #[serde(deserialize_with="required")] prior_receipt_ref: Option<ExactRef>
});
data!(pub(super) MutationResult {
    receipt: Receipt, durability: Durability,
    #[serde(deserialize_with="required")] handle: Option<Handle>
});
data!(pub(super) LookupQuery { contract:String, authority_id:String, request_id:String });
data!(pub(super) LookupView {
    contract:String, outcome:LookupOutcome,
    #[serde(deserialize_with="required")] receipt:Option<Receipt>, publication:Publication,
    #[serde(deserialize_with="required")] handle:Option<Handle>
});
data!(pub(super) StatusQuery { contract:String, handle_ref:ExactRef, now_unix_ms:u64 });
data!(pub(super) StatusView {
    contract:String, checkpoint_ref:ExactRef, checkpoint:Checkpoint, effective_phase:Phase, owner:OwnerState,
    #[serde(deserialize_with="required")] progress:Option<crate::coordination::native::types::Progress>,
    read_only:bool, dispatch_authorized:bool
});
data!(pub(super) CheckpointPayload {
    previous_checkpoint_ref: ExactRef, checkpoint: Checkpoint,
    #[serde(deserialize_with="required")] handle: Option<Handle>,
    #[serde(deserialize_with="required")] claim: Option<Claim>,
    #[serde(deserialize_with="required")] owner: Option<Owner>,
    #[serde(deserialize_with="required")] cleanup_scope: Option<CleanupScope>
});
choices!(pub(super) JournalOperation { Run, Stop, Reconcile, Checkpoint });
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum JournalPayload {
    Run(PlanSelector),
    Handle(HandleSelector),
    Checkpoint(Box<CheckpointPayload>),
}
data!(pub(super) JournalRequest {
    contract: String, authority_id: String, request_id: String, expected_revision: u64,
    at_unix_ms: u64, operation: JournalOperation, payload: JournalPayload
});
impl From<Request> for JournalRequest {
    fn from(r: Request) -> Self {
        Self {
            contract: r.contract,
            authority_id: r.authority_id,
            request_id: r.request_id,
            expected_revision: r.expected_revision,
            at_unix_ms: r.at_unix_ms,
            operation: match r.operation {
                Operation::Run => JournalOperation::Run,
                Operation::Stop => JournalOperation::Stop,
                Operation::Reconcile => JournalOperation::Reconcile,
            },
            payload: match r.payload {
                RequestPayload::Run(p) => JournalPayload::Run(p),
                RequestPayload::Handle(p) => JournalPayload::Handle(p),
            },
        }
    }
}
data!(pub(super) Record {
    request: JournalRequest, checkpoint: Checkpoint,
    #[serde(deserialize_with="required")] handle: Option<Handle>,
    #[serde(deserialize_with="required")] claim: Option<Claim>,
    #[serde(deserialize_with="required")] owner: Option<Owner>,
    #[serde(deserialize_with="required")] cleanup_scope: Option<CleanupScope>
});
data!(pub(super) Frame {
    contract: String, authority_id: String, revision: u64,
    #[serde(deserialize_with="required")] previous_ref: Option<ExactRef>, phase: FramePhase,
    request_ref: ExactRef,
    #[serde(deserialize_with="required")] record: Option<Record>,
    #[serde(deserialize_with="required")] receipt: Option<Receipt>,
    #[serde(deserialize_with="required")] stage_ref: Option<ExactRef>, at_unix_ms: u64
});
