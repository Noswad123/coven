//! Closed wire DATA. None of these deserializable types is a capability.
use super::*;
use crate::native_delivery::{
    WireData,
    wire::{Caller, Claim, Workspace},
};
use serde::{Deserialize, Deserializer, Serialize};

fn required<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    Option::deserialize(d)
}
fn required_null<'de, D: Deserializer<'de>>(d: D) -> Result<(), D::Error> {
    <()>::deserialize(d)
}
macro_rules! data {
    ($name:ident { $($(#[$attr:meta])* $field:ident: $ty:ty),* $(,)? }) => {
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name { $($(#[$attr])* pub $field: $ty),* }
    };
}
macro_rules! choices {
    ($name:ident { $($v:ident),* $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all="snake_case")]
        pub enum $name { $($v),* }
    };
}
choices!(Purpose {
    Contribute,
    Compose,
    Verify
});
choices!(PilotOperation {
    Reserve,
    Admit,
    Cancel
});
impl PilotOperation {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Reserve => "reserve",
            Self::Admit => "admit",
            Self::Cancel => "cancel",
        }
    }
}
choices!(UnknownReason {
    NativeUnknown,
    StorageUncertain,
    StopUnconfirmed,
    SourceDrift
});
choices!(Reason {
    SchemaInvalid,
    Unauthorized,
    KeyConflict,
    RevisionConflict,
    ClockRegression,
    BindingMismatch,
    SelectionPending,
    SelectionClosed,
    SourceBlocked,
    DependencyBlocked,
    ProfileUnqualified,
    NativeUnknown,
    ReviewBlocked,
    StorageLimit,
    AuthorityUnknown,
    AuthorityCorrupt,
    StorageUncertain
});
choices!(Outcome { Recorded, Rejected });
choices!(Durability {
    Committed,
    DurabilityUncertain
});
choices!(ErrorOutcome {
    InvalidRequest,
    Conflict,
    Unknown
});
choices!(Phase { Stage, Confirm });
choices!(Publication {
    Confirmed,
    Pending,
    Absent
});
choices!(Origin {
    ControlledProducer,
    NativeRuntime,
    Unestablished
});
choices!(Currentness {
    Current,
    Missing,
    Denied,
    Mismatch,
    Unestablished
});

data!(CandidateBinding {
    caller: Caller,
    assignment_revision: u64,
    seal_ref: ExactRef,
    result_artifact_ref: ExactRef,
    source_manifest_ref: ExactRef
});
data!(Selection {
    packet_ref: ExactRef, source_manifest_ref: ExactRef, context_ref: ExactRef, inputs_ref: ExactRef,
    #[serde(deserialize_with="required")] composition_vector_ref: Option<ExactRef>,
    #[serde(deserialize_with="required")] candidate: Option<CandidateBinding>
});
data!(BindBatch {
    batch_ref: ExactRef, authorized_batch_vector_ref: ExactRef,
    #[serde(deserialize_with="required")] previous_batch_ref: Option<ExactRef>, freshness_ms: u64
});
data!(DeclareSlot {
    caller: Caller, purpose: Purpose, owner_ref: ExactRef, ticket_ref: ExactRef,
    ticket_revision: u64, scope_ref: ExactRef, profile_ref: ExactRef,
    #[serde(deserialize_with="required")] previous_attempt_id: Option<String>,
    #[serde(deserialize_with="required")] selection: Option<Selection>
});
data!(FinalizeSlot {
    caller: Caller,
    expected_assignment_revision: u64,
    selection: Selection
});
data!(PrepareEffect {
    caller: Caller,
    assignment_revision: u64,
    operation: PilotOperation,
    request_ref: ExactRef,
    request_sha256: String
});
data!(MarkUnknown {
    caller: Caller,
    assignment_revision: u64,
    reason: UnknownReason
});
data!(RecordClaim {
    caller: Caller, assignment_revision: u64,
    #[serde(deserialize_with="required")] previous_claim_ref: Option<ExactRef>, claim: Claim
});
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "operation",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Control {
    BindBatch(BindBatch),
    DeclareSlot(Box<DeclareSlot>),
    FinalizeSlot(Box<FinalizeSlot>),
    PrepareEffect(PrepareEffect),
    MarkUnknown(MarkUnknown),
    RecordClaim(RecordClaim),
}
// Explicit fields, rather than flatten, preserve rejection of unknown envelope keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub contract: String,
    pub authority_id: String,
    pub request_id: String,
    pub expected_revision: u64,
    pub at_unix_ms: u64,
    pub control: Control,
}
// A private wire intermediate preserves the exact flat envelope while the public
// request is a closed typed sum. Unknown and missing fields reject before use.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestData {
    contract: String,
    authority_id: String,
    request_id: String,
    expected_revision: u64,
    at_unix_ms: u64,
    operation: String,
    payload: serde_json::Value,
}
impl Serialize for Request {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let operation = serde_json::to_value(&self.control).map_err(serde::ser::Error::custom)?;
        RequestData {
            contract: self.contract.clone(),
            authority_id: self.authority_id.clone(),
            request_id: self.request_id.clone(),
            expected_revision: self.expected_revision,
            at_unix_ms: self.at_unix_ms,
            operation: operation["operation"].as_str().unwrap().into(),
            payload: operation["payload"].clone(),
        }
        .serialize(s)
    }
}
impl<'de> Deserialize<'de> for Request {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let wire = RequestData::deserialize(d)?;
        let control = serde_json::from_value(
            serde_json::json!({"operation":wire.operation,"payload":wire.payload}),
        )
        .map_err(serde::de::Error::custom)?;
        Ok(Self {
            contract: wire.contract,
            authority_id: wire.authority_id,
            request_id: wire.request_id,
            expected_revision: wire.expected_revision,
            at_unix_ms: wire.at_unix_ms,
            control,
        })
    }
}
impl Request {
    pub fn decode(raw: &[u8]) -> crate::Result<Self> {
        let r: Self = super::decode(raw)?;
        r.validate()?;
        Ok(r)
    }
    pub fn control(&self) -> crate::Result<Control> {
        Ok(self.control.clone())
    }
    pub(super) fn operation(&self) -> &'static str {
        match self.control {
            Control::BindBatch(_) => "bind_batch",
            Control::DeclareSlot(_) => "declare_slot",
            Control::FinalizeSlot(_) => "finalize_slot",
            Control::PrepareEffect(_) => "prepare_effect",
            Control::MarkUnknown(_) => "mark_unknown",
            Control::RecordClaim(_) => "record_claim",
        }
    }
    pub(super) fn payload(&self) -> crate::Result<serde_json::Value> {
        Ok(serde_json::to_value(&self.control)?["payload"].clone())
    }
    pub(super) fn validate(&self) -> crate::Result<()> {
        use crate::coordination::codec::{id, uint};
        require(
            self.contract == CONTRACT && encode(self)?.len() <= LIMIT,
            "schema_invalid",
        )?;
        id(&serde_json::json!(self.authority_id))?;
        id(&serde_json::json!(self.request_id))?;
        uint(&serde_json::json!(self.expected_revision))?;
        uint(&serde_json::json!(self.at_unix_ms))?;
        let c = self.control()?;
        match &c {
            Control::BindBatch(p) => {
                p.batch_ref.validate()?;
                p.authorized_batch_vector_ref.validate()?;
                if let Some(r) = &p.previous_batch_ref {
                    r.validate()?;
                }
                require((1..=300_000).contains(&p.freshness_ms), "schema_invalid")?;
            }
            Control::DeclareSlot(p) => {
                p.caller.validate()?;
                for r in [&p.owner_ref, &p.ticket_ref, &p.scope_ref, &p.profile_ref] {
                    r.validate()?;
                }
                uint(&serde_json::json!(p.ticket_revision))?;
                if let Some(s) = &p.selection {
                    s.validate()?;
                }
                if let Some(s) = &p.previous_attempt_id {
                    id(&serde_json::json!(s))?;
                }
            }
            Control::FinalizeSlot(p) => {
                p.caller.validate()?;
                uint(&serde_json::json!(p.expected_assignment_revision))?;
                p.selection.validate()?;
            }
            Control::PrepareEffect(p) => {
                p.caller.validate()?;
                uint(&serde_json::json!(p.assignment_revision))?;
                p.request_ref.validate()?;
                crate::coordination::codec::digest(&serde_json::json!(p.request_sha256))?;
            }
            Control::MarkUnknown(p) => {
                p.caller.validate()?;
                uint(&serde_json::json!(p.assignment_revision))?;
            }
            Control::RecordClaim(p) => {
                p.caller.validate()?;
                uint(&serde_json::json!(p.assignment_revision))?;
                p.claim.validate()?;
                if let Some(r) = &p.previous_claim_ref {
                    r.validate()?;
                }
            }
        }
        if let Some(caller) = c.caller() {
            require(caller.authority_id == self.authority_id, "schema_invalid")?;
        }
        Ok(())
    }
}
impl Control {
    pub(super) fn caller(&self) -> Option<&Caller> {
        match self {
            Self::BindBatch(_) => None,
            Self::DeclareSlot(p) => Some(&p.caller),
            Self::FinalizeSlot(p) => Some(&p.caller),
            Self::PrepareEffect(p) => Some(&p.caller),
            Self::MarkUnknown(p) => Some(&p.caller),
            Self::RecordClaim(p) => Some(&p.caller),
        }
    }
}
impl Selection {
    pub(super) fn validate(&self) -> crate::Result<()> {
        for r in [
            &self.packet_ref,
            &self.source_manifest_ref,
            &self.context_ref,
            &self.inputs_ref,
        ] {
            r.validate()?;
        }
        if let Some(r) = &self.composition_vector_ref {
            r.validate()?;
        }
        if let Some(c) = &self.candidate {
            c.caller.validate()?;
            require(c.assignment_revision <= SAFE, "schema_invalid")?;
            for r in [&c.seal_ref, &c.result_artifact_ref, &c.source_manifest_ref] {
                r.validate()?;
            }
        }
        Ok(())
    }
}
data!(SourceCheckData {
    caller: Caller, assignment_revision: u64, source_manifest_ref: ExactRef,
    checked_at_unix_ms: u64,
    #[serde(deserialize_with="required")] valid_until_unix_ms: Option<u64>,
    currentness: Currentness, applicability_generation: ExactRef,
    applicability_refs: Vec<ExactRef>, decision_refs: Vec<ExactRef>
});
impl SourceCheckData {
    pub(super) fn validate(&self) -> crate::Result<()> {
        self.caller.validate()?;
        self.source_manifest_ref.validate()?;
        self.applicability_generation.validate()?;
        require(
            self.assignment_revision <= SAFE && self.checked_at_unix_ms <= SAFE,
            "schema_invalid",
        )?;
        require(
            match (self.currentness, self.valid_until_unix_ms) {
                (Currentness::Current, Some(t)) => self.checked_at_unix_ms <= t && t <= SAFE,
                (Currentness::Current, None) => false,
                (_, None) => true,
                _ => false,
            },
            "schema_invalid",
        )?;
        for a in [&self.applicability_refs, &self.decision_refs] {
            require(
                a.len() <= 256 && a.windows(2).all(|w| w[0] < w[1]),
                "schema_invalid",
            )?;
            for r in a {
                r.validate()?;
            }
        }
        Ok(())
    }
    pub(super) fn current(&self, now: u64, freshness: u64) -> bool {
        self.currentness == Currentness::Current
            && self.checked_at_unix_ms <= now
            && self.valid_until_unix_ms.is_some_and(|t| now <= t)
            && now - self.checked_at_unix_ms <= freshness
    }
}
data!(StoredRecord { kind: String, payload: serde_json::Value, source_checks: Vec<SourceCheckData> });
data!(Receipt {
    contract: String, authority_id: String, request_id: String, request_sha256: String,
    revision: u64, outcome: Outcome,
    #[serde(deserialize_with="required")] reason: Option<Reason>,
    #[serde(deserialize_with="required")] record_ref: Option<ExactRef>
});
data!(MutationReport {
    receipt: Receipt,
    durability: Durability,
    current_revision: u64
});
data!(Error {
    contract: String, outcome: ErrorOutcome, reason: Reason,
    #[serde(deserialize_with="required")] prior_receipt_ref: Option<ExactRef>
});
impl Error {
    pub(super) fn new(reason: Reason) -> Self {
        let outcome = match reason {
            Reason::KeyConflict | Reason::RevisionConflict | Reason::ClockRegression => {
                ErrorOutcome::Conflict
            }
            Reason::AuthorityUnknown | Reason::AuthorityCorrupt | Reason::StorageUncertain => {
                ErrorOutcome::Unknown
            }
            _ => ErrorOutcome::InvalidRequest,
        };
        Self {
            contract: CONTRACT.into(),
            outcome,
            reason,
            prior_receipt_ref: None,
        }
    }
}
pub type NativeResult<T> = Result<T, Error>;
data!(Frame {
    contract: String, authority_id: String, revision: u64,
    #[serde(deserialize_with="required")] previous_ref: Option<ExactRef>, phase: Phase,
    request_ref: ExactRef,
    #[serde(deserialize_with="required")] request: Option<Request>,
    #[serde(deserialize_with="required")] record: Option<StoredRecord>,
    #[serde(deserialize_with="required")] receipt: Option<Receipt>,
    #[serde(deserialize_with="required")] stage_ref: Option<ExactRef>, at_unix_ms: u64
});
data!(LookupQuery {
    contract: String,
    authority_id: String,
    request_id: String
});
data!(Lookup {
    contract: String, outcome: String,
    #[serde(deserialize_with="required")] receipt: Option<Receipt>, publication: Publication,
    // ARC-0036 owns import. This field is always required null in this component.
    #[serde(deserialize_with="required_null")] import_metadata: ()
});
data!(ProgressQuery {
    contract: String,
    authority_id: String,
    batch_ref: ExactRef,
    now_unix_ms: u64,
    max_age_ms: u64
});
data!(AttemptView {
    caller: Caller, assignment_revision: u64,
    #[serde(deserialize_with="required")] selection: Option<Selection>,
    #[serde(deserialize_with="required")] reservation_ref: Option<ExactRef>,
    #[serde(deserialize_with="required")] admission_ref: Option<ExactRef>,
    #[serde(deserialize_with="required")] cancellation_ref: Option<ExactRef>,
    #[serde(deserialize_with="required")] seal_ref: Option<ExactRef>,
    #[serde(deserialize_with="required")] observation: Option<serde_json::Value>,
    profile_ref: ExactRef, origin: Origin, publication: Publication
});
data!(Progress {
    contract: String, authority_id: String, workspace_binding: Workspace, revision: u64,
    batch_ref: ExactRef, authorized_batch_vector_ref: ExactRef,
    #[serde(deserialize_with="required")] composition_vector_ref: Option<ExactRef>,
    rows: Vec<crate::native_delivery::wire::Row>, attempts: Vec<AttemptView>, blockers: Vec<String>,
    read_only: bool, dispatch_authorized: bool, native_run_qualified: bool
});
impl Progress {
    /// Pure reporting DATA, not delivery authority. Query clock values are not
    /// part of the basis: only material row/freshness/blocker changes affect it.
    pub fn basis(&self) -> crate::Result<crate::native_delivery::wire::Basis> {
        require(
            self.contract == CONTRACT
                && self.read_only
                && !self.dispatch_authorized
                && !self.native_run_qualified,
            "schema_invalid",
        )?;
        let basis = crate::native_delivery::wire::Basis {
            batch_ref: self.batch_ref.clone(),
            authorized_batch_vector_ref: self.authorized_batch_vector_ref.clone(),
            composition_vector_ref: self.composition_vector_ref.clone(),
            rows: self.rows.clone(),
            blockers: self.blockers.clone(),
            next_gate: "ARC-0036 verified import and explicit semantic services".into(),
        };
        basis.validate()?;
        Ok(basis)
    }
}
