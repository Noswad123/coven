//! Closed journal DATA. None of these deserializable records is authority.
use super::*;
use n::wire::{ExactRef, Receive, Report, Selector, Status};
use serde::{Deserialize, Deserializer, Serialize};

fn required<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    Option::deserialize(d)
}
macro_rules! data {
    ($name:ident { $($(#[$attr:meta])* $field:ident: $ty:ty),* $(,)? }) => {
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name { $($(#[$attr])* pub $field: $ty),* }
    };
}
macro_rules! choices {
    ($name:ident { $($variant:ident),* $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all="snake_case")]
        pub enum $name { $($variant),* }
    };
}
choices!(Reason {
    SchemaInvalid,
    UnsupportedContract,
    Unauthorized,
    KeyConflict,
    RevisionConflict,
    ClockRegression,
    BindingMismatch,
    AuthorityUnknown,
    AuthorityCorrupt,
    OwnerUnavailable,
    ProfileUnqualified,
    SourceBlocked,
    DependencyBlocked,
    ReviewBlocked,
    StorageLimit,
    StorageUncertain,
    NativeUnknown,
    Deadline,
    StopUnconfirmed,
    ReportingUnsupported
});
choices!(State {
    Prepared,
    Claimed,
    Withheld,
    Rejected,
    Unknown,
    Received
});
choices!(RecordState {
    Withheld,
    Rejected,
    Unknown,
    Received
});
choices!(Outcome { Recorded, Rejected });
choices!(ErrorOutcome {
    InvalidRequest,
    Conflict,
    Unknown
});
choices!(Durability {
    Committed,
    DurabilityUncertain
});
choices!(Phase { Stage, Confirm });
choices!(Publication {
    Confirmed,
    Pending,
    Absent
});

data!(Prepare {
    report: Report,
    receive: Receive
});
data!(IntentSelector {
    intent_ref: ExactRef
});
data!(RecordOutcome { intent_ref: ExactRef,
    #[serde(deserialize_with="required")] evidence_ref: Option<ExactRef>, state: RecordState });
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "operation",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Operation {
    Prepare(Box<Prepare>),
    Claim(IntentSelector),
    Reconcile(IntentSelector),
    Record(RecordOutcome),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub contract: String,
    pub authority_id: String,
    pub request_id: String,
    pub expected_revision: u64,
    pub at_unix_ms: u64,
    pub operation: Operation,
}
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
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let op = serde_json::to_value(&self.operation).map_err(serde::ser::Error::custom)?;
        RequestData {
            contract: self.contract.clone(),
            authority_id: self.authority_id.clone(),
            request_id: self.request_id.clone(),
            expected_revision: self.expected_revision,
            at_unix_ms: self.at_unix_ms,
            operation: op["operation"].as_str().unwrap().into(),
            payload: op["payload"].clone(),
        }
        .serialize(s)
    }
}
impl<'de> Deserialize<'de> for Request {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let r = RequestData::deserialize(d)?;
        let operation = serde_json::from_value(
            serde_json::json!({"operation":r.operation,"payload":r.payload}),
        )
        .map_err(serde::de::Error::custom)?;
        Ok(Self {
            contract: r.contract,
            authority_id: r.authority_id,
            request_id: r.request_id,
            expected_revision: r.expected_revision,
            at_unix_ms: r.at_unix_ms,
            operation,
        })
    }
}
data!(ReportClaim {
    intent_ref: ExactRef,
    owner_generation: String,
    secret_sha256: String
});
data!(Intent { report: Report, receive: Receive, binding_sha256: String, state: State,
    #[serde(deserialize_with="required")] claim: Option<ReportClaim>, evidence_refs: Vec<ExactRef> });
data!(Evidence { selector: Selector, receipt: n::wire::Receipt,
    #[serde(deserialize_with="required")] status: Option<Status>, profile_ref: ExactRef, verified_at_unix_ms: u64 });
data!(Record { request: Request, intent: Intent,
    #[serde(deserialize_with="required")] evidence: Option<Evidence> });
data!(Receipt { contract: String, authority_id: String, request_id: String, request_sha256: String,
    revision: u64, outcome: Outcome,
    #[serde(deserialize_with="required")] reason: Option<Reason>,
    #[serde(deserialize_with="required")] record_ref: Option<ExactRef> });
data!(Frame { contract: String, authority_id: String, revision: u64,
    #[serde(deserialize_with="required")] previous_ref: Option<ExactRef>, phase: Phase, request_ref: ExactRef,
    #[serde(deserialize_with="required")] record: Option<Record>,
    #[serde(deserialize_with="required")] receipt: Option<Receipt>,
    #[serde(deserialize_with="required")] stage_ref: Option<ExactRef>, at_unix_ms: u64 });
data!(Error { contract: String,
    #[serde(deserialize_with="required")] authority_id: Option<String>,
    #[serde(deserialize_with="required")] request_id: Option<String>, outcome: ErrorOutcome, reason: Reason,
    #[serde(deserialize_with="required")] prior_receipt_ref: Option<ExactRef> });
data!(LookupQuery {
    contract: String,
    authority_id: String,
    request_id: String
});
data!(StatusQuery {
    contract: String,
    authority_id: String,
    intent_ref: ExactRef
});
data!(Lookup { contract: String, outcome: String,
    #[serde(deserialize_with="required")] receipt: Option<Receipt>, publication: Publication,
    #[serde(deserialize_with="required")] intent: Option<Intent> });
data!(StatusView {
    contract: String,
    intent: Intent,
    read_only: bool
});
data!(MutationResult {
    receipt: Receipt,
    durability: Durability
});

impl Intent {
    pub fn reference(&self) -> Result<ExactRef> {
        reference(
            Domain::Intent,
            &Prepare {
                report: self.report.clone(),
                receive: self.receive.clone(),
            },
        )
    }
}
impl Request {
    pub fn decode(raw: &[u8]) -> Result<Self> {
        let request: Self = serde_json::from_value(n::parse_json(raw)?)?;
        schema::request(&request)?;
        Ok(request)
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        schema::request(self)?;
        encode(self)
    }
}
impl Frame {
    pub fn decode(raw: &[u8]) -> Result<Self> {
        let frame: Self = serde_json::from_value(n::parse_json(raw)?)?;
        schema::frame(&frame)?;
        Ok(frame)
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        schema::frame(self)?;
        encode(self)
    }
}
