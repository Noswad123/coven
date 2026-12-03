//! Closed untrusted DTOs. Deserialization is not authentication or native evidence.
use serde::{Deserialize, Deserializer, Serialize};

fn required<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    Option::deserialize(d)
}
fn required_null<'de, D: Deserializer<'de>>(d: D) -> Result<(), D::Error> {
    <()>::deserialize(d)
}
macro_rules! data {
    ($(#[$meta:meta])* $name:ident { $($(#[$attr:meta])* $field:ident: $ty:ty),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name { $($(#[$attr])* pub $field: $ty),* }
    };
}

data!(
    #[derive(PartialOrd, Ord)]
    ExactRef {
        id: String,
        sha256: String
    }
);
data!(
    #[derive(PartialOrd, Ord)]
    Caller {
        authority_id: String,
        run_id: String,
        assignment_id: String,
        attempt_id: String
    }
);
data!(Sender {
    controller_authority_id: String,
    run_id: String
});
data!(Workspace {
    workspace_id: String,
    epoch_id: String
});
data!(AuthorizedRole {
    caller: Caller,
    purpose: String,
    task_ref: ExactRef,
    source_constraints_ref: ExactRef,
    action_ceiling: String
});
data!(AuthorizedVector {
    contract: String, sender: Sender, workspace_binding: Workspace, roles: Vec<AuthorizedRole>
});
data!(Batch {
    contract: String,
    sender: Sender,
    authorized_batch_vector_ref: ExactRef
});
data!(SummaryPolicy {
    trigger: String,
    renderer: String,
    max_report_bytes: u64
});
data!(ClaimCheck { name: String, claimed_outcome: String, evidence_refs: Vec<ExactRef> });
data!(Claim {
    claimed_status: String, summary: String, reported_checks: Vec<ClaimCheck>,
    blockers: Vec<String>, next_gate: String
});
data!(Row {
    caller: Caller, purpose: String, assignment_revision: u64, phase: String,
    freshness: String, source_state: String,
    #[serde(deserialize_with = "required")] source_manifest_ref: Option<ExactRef>,
    #[serde(deserialize_with = "required")] candidate_seal_ref: Option<ExactRef>,
    #[serde(deserialize_with = "required")] result_artifact_ref: Option<ExactRef>,
    #[serde(deserialize_with = "required")] claim: Option<Claim>,
    verification_refs: Vec<ExactRef>, human_decision_refs: Vec<ExactRef>,
    blockers: Vec<String>, next_gate: String
});
data!(Basis {
    batch_ref: ExactRef, authorized_batch_vector_ref: ExactRef,
    #[serde(deserialize_with = "required")] composition_vector_ref: Option<ExactRef>,
    rows: Vec<Row>, blockers: Vec<String>, next_gate: String
});
data!(Report {
    contract: String,
    batch_ref: ExactRef,
    basis_sha256: String,
    logical_summary_key: String,
    basis: Basis,
    summary_policy: SummaryPolicy,
    summary_utf8: String
});
data!(SummaryKey {
    batch_ref: ExactRef,
    basis_sha256: String,
    summary_policy: SummaryPolicy
});
data!(Contribution {
    caller: Caller,
    assignment_revision: u64,
    seal_ref: ExactRef,
    result_artifact_ref: ExactRef,
    source_manifest_ref: ExactRef,
    consumption_ref: ExactRef
});
data!(Exclusion {
    assignment_id: String,
    decision_ref: ExactRef,
    reason: String
});
data!(CompositionVector {
    contract: String, run_id: String, composer_caller: Caller, composer_revision: u64,
    contributions: Vec<Contribution>, exclusions: Vec<Exclusion>
});

data!(Configuration {
    agent: String,
    provider_id: String,
    model_id: String,
    variant: String
});
data!(ConnectionDescriptor {
    kind: String,
    adapter_build_ref: ExactRef,
    sdk_build_ref: ExactRef,
    endpoint: String,
    model_id: String,
    credential_ref: ExactRef,
    provenance_ref: ExactRef
});
data!(Policy {
    kind: String,
    tools: String,
    actions: String,
    transport: String,
    provider_turns: u64,
    retries: u64,
    max_duration_ms: u64,
    max_output_tokens: u64,
    max_summary_bytes: u64,
    context: String
});
data!(Destination {
    kind: String,
    receiver_id: String,
    directory: String,
    directory_device: String,
    directory_inode: String,
    socket: String,
    socket_device: String,
    socket_inode: String,
    runtime_id: String,
    session_id: String,
    project_id: String,
    #[serde(deserialize_with = "required_null")]
    workspace_id: (),
    context_generation: String,
    channel: String,
    configuration_sha256: String,
    connection_sha256: String
});
data!(Grant {
    receiver_id: String,
    sender: Sender,
    batch_ref: ExactRef,
    authorized_batch_vector_ref: ExactRef,
    summary_policy: SummaryPolicy,
    destination_ref: ExactRef,
    policy_sha256: String,
    configuration_sha256: String,
    connection_sha256: String,
    not_before_unix_ms: u64,
    expires_at_unix_ms: u64
});
data!(ConsentRecord {
    consent_id: String,
    generation: u64,
    grant: Grant
});
data!(Revocation {
    consent_ref: ExactRef,
    revoked_at_unix_ms: u64
});
data!(ReadAuthority {
    read_id: String,
    generation: u64,
    receiver_id: String,
    sender: Sender,
    delivery_key: String,
    binding_sha256: String,
    not_before_unix_ms: u64,
    expires_at_unix_ms: u64
});
data!(Capabilities {
    contract: String,
    receiver_id: String,
    receive: bool,
    lookup: bool,
    status: bool,
    automatic_report: bool,
    max_report_bytes: u64
});
data!(Receive {
    contract: String,
    delivery_key: String,
    logical_summary_key: String,
    basis_sha256: String,
    report_ref: ExactRef,
    report_utf8: String,
    report_bytes: u64,
    report_sha256: String,
    batch_ref: ExactRef,
    authorized_batch_vector_ref: ExactRef,
    sender: Sender,
    summary_policy: SummaryPolicy,
    destination: Destination,
    destination_ref: ExactRef,
    consent_ref: ExactRef,
    policy: Policy
});
data!(DeliveryKey {
    logical_summary_key: String,
    destination_ref: ExactRef
});
data!(Selector {
    contract: String,
    receiver_id: String,
    delivery_key: String,
    expected_binding_sha256: String,
    read_authorization_ref: ExactRef
});
data!(Message { session_id: String, message_id: String, part_ids: Vec<String>, message_sha256: String });
data!(EventRange {
    aggregate_id: String,
    first_seq: u64,
    last_seq: u64
});
data!(Receipt {
    contract: String,
    receipt_id: String,
    receiver_id: String,
    delivery_key: String,
    binding_sha256: String,
    report_ref: ExactRef,
    report_sha256: String,
    report_bytes: u64,
    batch_ref: ExactRef,
    authorized_batch_vector_ref: ExactRef,
    destination_ref: ExactRef,
    consent_ref: ExactRef,
    policy_sha256: String,
    acceptance_owner_generation: String,
    message: Message,
    event_range: EventRange,
    accepted_at_unix_ms: u64
});
data!(Scheduling {
    state: String, acceptance_owner_generation: String,
    #[serde(deserialize_with = "required")] claim_id: Option<String>,
    #[serde(deserialize_with = "required")] runtime_id: Option<String>,
    #[serde(deserialize_with = "required")] reason: Option<String>
});
data!(Turn {
    state: String,
    #[serde(deserialize_with = "required")] turn_id: Option<String>,
    #[serde(deserialize_with = "required")] assistant_message_id: Option<String>,
    #[serde(deserialize_with = "required")] reason: Option<String>
});
data!(Summary {
    state: String,
    #[serde(deserialize_with = "required")] publication_ref: Option<ExactRef>,
    #[serde(deserialize_with = "required")] publication: Option<Box<Publication>>
});
data!(Status {
    contract: String,
    receiver_id: String,
    delivery_key: String,
    binding_sha256: String,
    revision: u64,
    receipt_ref: ExactRef,
    message_presence: String,
    scheduling: Scheduling,
    turn: Turn,
    summary: Summary
});
data!(Publication {
    contract: String,
    publication_id: String,
    delivery_key: String,
    turn_id: String,
    session_id: String,
    assistant_message_id: String,
    parent_message_id: String,
    summary_utf8: String,
    summary_bytes: u64,
    summary_sha256: String,
    message_sha256: String,
    published_at_unix_ms: u64
});
data!(WireError {
    code: String, delivery: String,
    #[serde(deserialize_with = "required")] receipt_ref: Option<ExactRef>
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum Success {
    #[serde(rename = "native_report_received")]
    Received {
        receipt_ref: ExactRef,
        receipt: Box<Receipt>,
        status: Box<Status>,
    },
    #[serde(rename = "native_report_lookup")]
    Lookup {
        outcome: String,
        #[serde(deserialize_with = "required")]
        receipt_ref: Option<ExactRef>,
        #[serde(deserialize_with = "required")]
        receipt: Option<Box<Receipt>>,
    },
    #[serde(rename = "native_report_status")]
    Status {
        outcome: String,
        #[serde(deserialize_with = "required")]
        status: Option<Box<Status>>,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Parameters {
    Receive(Box<Receive>),
    Selector(Selector),
}
data!(Request {
    version: u64,
    id: String,
    method: String,
    params: Parameters
});
data!(Reply {
    version: u64,
    #[serde(deserialize_with = "required")] id: Option<String>,
    runtime_id: String,
    #[serde(deserialize_with = "required")] result: Option<Box<Success>>,
    #[serde(deserialize_with = "required")] error: Option<WireError>
});

data!(Created { created: u64 });
data!(Completed {
    created: u64,
    completed: u64
});
data!(NativeModel {
    #[serde(rename = "providerID")]
    provider_id: String,
    #[serde(rename = "modelID")]
    model_id: String,
    variant: String
});
data!(UserInfo {
    id: String,
    #[serde(rename = "sessionID")]
    session_id: String,
    role: String,
    time: Created,
    agent: String,
    model: NativeModel
});
data!(NativeRequestTextPart {
    id: String,
    #[serde(rename = "messageID")]
    message_id: String,
    #[serde(rename = "sessionID")]
    session_id: String,
    #[serde(rename = "type")]
    kind: String,
    text: String,
    ignored: bool
});
data!(NativeSummaryTextPart {
    id: String,
    #[serde(rename = "messageID")]
    message_id: String,
    #[serde(rename = "sessionID")]
    session_id: String,
    #[serde(rename = "type")]
    kind: String,
    text: String
});
data!(NativePath {
    cwd: String,
    root: String
});
data!(Cache {
    read: u64,
    write: u64
});
data!(Tokens {
    input: u64,
    output: u64,
    reasoning: u64,
    cache: Cache
});
data!(AssistantInfo {
    id: String,
    #[serde(rename = "sessionID")]
    session_id: String,
    role: String,
    time: Completed,
    #[serde(rename = "parentID")]
    parent_id: String,
    #[serde(rename = "modelID")]
    model_id: String,
    #[serde(rename = "providerID")]
    provider_id: String,
    mode: String,
    agent: String,
    path: NativePath,
    cost: u64,
    tokens: Tokens,
    variant: String,
    finish: String
});
data!(NativeRequestMessage { info: UserInfo, parts: Vec<NativeRequestTextPart> });
data!(NativeSummaryMessage { info: AssistantInfo, parts: Vec<NativeSummaryTextPart> });
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NativeMessage {
    Request(NativeRequestMessage),
    Summary(NativeSummaryMessage),
}
