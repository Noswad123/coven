# Bounded local handoff reporting v1

ARC-0023's parent-approved local increment. **Production delivery is
unsupported/manual.** This module does not wake a parent, call a model/provider,
watch files, submit native work, decide acceptance, or implement a mailbox.
Fixture receipts never establish real delivery or ticket acceptance. The larger
capability proposal is historical, not this implementation's authority.

## Closed wire contract and trust

Namespace `coven.handoff-reporting.v1`. Strict duplicate-free UTF-8, safe unsigned
integers and canonical sorted object keys use the existing pilot codec, without
changing its hash domains. Local hashes use exactly
`coven.handoff-reporting.v1/<kind>\n` plus canonical JSON. Kinds are
batch/handoff/basis/report/summary-key/delivery-key/frame. `Ref={id,sha256}` and
Caller have unchanged pilot shapes. Unknown fields/versions reject. Nullable
fields are required, not defaulted. IDs never become storage paths.

`apply` accepts exactly
`{contract,authority_id,request_id,expected_revision,at_unix_ms,operation,payload}`.
Only these four operations exist:

| Operation | Exact payload |
| --- | --- |
| bind_batch | batch_id,coordination_authority_id,workspace_binding,run_id,selections,summary_policy,destination |
| publish_handoff | batch_ref,caller,assignment_revision,source_manifest_ref,publication_id,supersedes_ref,body,evidence_refs |
| publish_report | batch_ref,expected_basis_sha256 |
| prepare_delivery | batch_ref,report_ref |

Batch binding is `{workspace_id,epoch_id}`. Each selection is exactly
`{caller,assignment_revision,ticket_ref,scope_ref,context_ref,inputs_ref,source_manifest_ref}`,
sorted uniquely by the four Caller components. Binding requires the current exact
coordination run, attempt, revision and declaration refs. Destination accepts only
`{kind:"manual"}`. Policy is exactly
`{trigger:"each_material_change",renderer:"actionable-v1",max_report_bytes:65536}`.

Body is `{claimed_status,summary,reported_checks,blockers,next_gate}`; status is
submitted/partial/blocked/failed. Checks are
`{name,claimed_outcome,evidence_refs}`, outcome passed/failed/not_run, sorted unique
by name. All ref lists are sorted unique `(id,sha256)`. Blocker order is retained.
Each selection has one initial publication followed by exact current predecessor
refs. Body/checks are worker claims, never verification or acceptance.

The injected `TrustedController` authorizes each mutation/service invocation;
worker JSON and actor names cannot supply this capability. Artifact/source/fixture
receiver capabilities are cooperating controller inputs, not same-UID security.
Callbacks must not reacquire the workspace lock or perform transport.

## Derived schemas (specified before implementation)

Derived DTOs are closed, including persisted forms. Their precise nesting is:

- `ArtifactResolution={ref,outcome}`, outcome resolved/missing/denied/mismatch.
  Resolved bytes are retained separately as `RetainedArtifact={ref,bytes}` with
  `bytes` an array of octets; the engine checks the exact raw SHA256 and size.
- `SourceResolution={source_manifest_ref,outcome,evidence_class}`, outcome
  current/missing/denied/mismatch/unestablished; class controller_asserted/fixture.
  The capability receives the whole frozen selection, so facts bind Caller and
  revision. The absent source implementation returns unestablished.
- `Publication={batch_ref,caller,assignment_revision,source_manifest_ref,publication_id,supersedes_ref,body,evidence_refs}`.
  Its Ref hashes this complete object in the handoff domain.
- `SelectedRow={selection,binding,assignment,publication_ref,publication,evidence,source}`.
  Binding is matching/missing/drifted. Assignment and both publication fields are
  required nullable. Evidence resolves the union of publication and check refs,
  in sorted unique order, including missing evidence for every claimed status.
- `Basis={batch_ref,summary_policy,run,rows}`. Run is the selected coordination run
  projection or null. Rows always include every frozen selection. Assignment is
  a closed projection of the existing coordination assignment fields listed below.
- `Report={contract,batch_ref,basis_sha256,logical_summary_key,basis,summary_utf8,native_qualified,automatic_delivery_supported}`;
  both flags are false. A report Ref hashes this object in the report domain.
- `Preview={contract,batch_ref,basis_sha256,logical_summary_key,report,artifacts}`.
  Artifacts are bounded retained resolved bytes, not resolver paths.

The selected assignment projection contains exactly declaration,
assignment_revision, attempt_id, previous_attempt_id, operational_phase,
candidate, freshness, observation_causal, reservation_ref, admission_ref,
cancellation_ref, sealed_result_ref, capsule_operations, unknown_reason, blocker,
next_gate, worker_claim, decisions, historical_decision_refs, observation,
evidence_class. Each field comes from validated public progress, not JSON input.
Observation retains every shared observation field except authority_revision and
observed_at_unix_ms. Current decisions retain their full existing closed records;
historical decisions contribute their exact decision refs. Run retains its public
closed projection (declaration, exclusions, consumption, blockers/readiness and
qualification limitations). Unselected runs/assignments never enter the basis.

The engine calls only `coordination::progress_with_guard` under the existing
workspace guard, with selected authority, controller time, age 60000 and planning
`[]`. It does not parse the coordination journal. Semantic basis excludes raw
coordination revision, query time, last_observed_at_unix_ms and nested observation
time/revision-only refreshes. Freshness/applicability, actual receipts and decision
changes remain material. Missing/drifted siblings remain visible; never silently
select a replacement attempt or wait for all workers.

`summary_utf8` is a deterministic actionable header followed by the complete
pretty-printed basis, including every row/check/evidence class and next gate.
Claims are explicitly unverified. Refuse reports over 64 KiB; never truncate.
Summary key hashes `{batch_ref,basis_sha256,summary_policy}`. Destination Ref hashes
the closed destination in the batch domain. Delivery key hashes
`{logical_summary_key,destination_ref}`. Store the first report for each logical
summary key; changed request IDs cannot bypass report/intent deduplication.

## API and immutable storage

`Controller::new(root,caller,artifacts,sources)` supplies explicit capabilities.
Methods are `apply(raw)`, `preview(raw)`, `lookup(raw)`, `status(raw)`,
`claim_dispatch(selector)`, `record_delivery(permit,adapter,receiver,now)`, and
`reconcile_delivery(selector,receiver)`; public read-only free functions are
`lookup` and `status`. Preview selector is the same as batch-status input.

Mutation receipt is exactly
`{contract,authority_id,request_id,request_sha256,revision,outcome,reason,record_ref}`,
outcome recorded/rejected, reason required nullable bounded static code, record_ref
required nullable. Request digest uses the frame domain. Storage durability is a
separate `Delivery`. Same-key identical request returns the original receipt
before CAS; changed request conflicts. New requests require exact revision and
nondecreasing controller time. Schema/authorization/CAS errors do not publish.

Lookup input `{contract,authority_id,request_id}` returns
`{contract,outcome,receipt}` with found/not_found and required nullable receipt.
Status/preview input `{contract,authority_id,batch_ref,now_unix_ms}`. Status returns
exactly `{contract,authority_id,revision,batch_ref,publication_heads,latest_report_ref,deliveries,native_qualified,automatic_delivery_supported,read_only}`.
Heads are `{caller,publication_ref}`. Delivery rows are
`{intent_ref,report_ref,delivery_key,delivery_state,message_acceptance,parent_wakeup,user_summary,evidence_class,receipt_ref,summary_ref}`;
last refs required nullable, evidence class unestablished/fixture; final flags
false/false/true. Unknown/missing authority is an error, never an initialized view.

Owned storage is only `state/handoff-reporting-v1/000001.json`, etc. Immutable
frames include predecessor digest, request/receipt or closed trusted service
record, derived record and retained artifact bytes. Hash/schema/binding/replay
checks cover the entire contiguous bounded prefix. No mutable authoritative index,
rotation, pruning, migration, repair or orphan adoption. Inert publication temps
are never authority and count toward the retained budget. Artifacts remain inside
frames and count toward the same hard budget; no split-to-bypass side files.

Under one guard the engine checks coordination binding, history, CAS and external
facts, derives the canonical basis, rechecks resolver bytes/source facts, then
publishes. External sources are not an atomic host snapshot: this is cooperative
controller checking, not adversarial filesystem isolation. File/link/parent-sync
uncertainty remains explicit. An explicit mutation confirms retained bytes;
reads never initialize, repair or confirm durability.

Limits: request/artifact/frame 1 MiB, 128 frames, 144 directory entries (including
inert temps), 16 MiB retained metadata,
64 selections/batch, 256 refs/list, 64 checks/publication, 64 blockers, 16 KiB/text
field, 64 KiB rendered report; lock wait 3 seconds. Reject exhaustion.
Before each append under the guard, rescan actual bounded regular-file bytes and
directory entries. Reserve two slots and twice the new frame's full byte length
for the frame and its potentially unremoved publication temp. No cached byte total
authorizes publication. This includes each positive-outcome append separately;
exhaustion never prunes existing history. If a first outcome fits but its successor
does not, retained unconfirmed fixture facts stay unknown on reload.

## One-shot dispatch and fixture-only recovery

Trusted service calls, not JSON verbs, claim/record/reconcile dispatch. Selector is
`{contract,authority_id,intent_ref,now_unix_ms}`. Claim rechecks current report basis
and exact selection/source/evidence eligibility. Drift reports may be published,
but obsolete/missing-source reports cannot dispatch. The one-shot claim is durable
before any permit/adapter. A private non-Clone/non-serializable permit contains a
fresh secret whose digest alone is persisted; no reconstruction from disk/IDs.
Only one controller can claim an intent. An unclaimed intent is not_attempted;
claimed unresolved state is unknown, including after restart or lost permit.

`record_delivery` consumes the permit, checks its exact claim under lock, releases
the guard, invokes the adapter once, then publishes the outcome under a new guard.
Dispatch linearizes at the durable claim; subsequent source changes do not rewrite
that historical snapshot. No adapter/transport runs under the publication lock.
Selected artifact/source callbacks do run under it and must not reacquire it or
invoke transport.
ManualAdapter performs no effects and returns unsupported_manual.

Adapter outcomes: UnsupportedManual, Rejected, Unknown, Fixture(receipt). Receipt
is exactly `{kind:"fixture_receiver_receipt",delivery_key,report_ref,destination_ref,receipt_id,message_ref,message_acceptance:"accepted",parent_wakeup,user_summary_ref}`.
Wakeup is unestablished/scheduled/observed; summary Ref required nullable. The
engine independently resolves the same exact-key recoverable receipt via injected
FixtureReceiver. No production/native receipt exists. Published summary requires
separate exact raw artifact resolution; missing summary evidence cannot establish
summary publication. Retained receipt/summary bytes count toward budgets.

Delivery state unsupported_manual/not_attempted/delivered/rejected/unknown;
message acceptance unestablished/accepted; wakeup unestablished/scheduled/observed;
summary unestablished/published. Delivered requires verified recoverable fixture
receipt, not message acceptance alone. Fixture facts stay fixture-classified;
native qualification and automatic delivery support remain false. Late lookup can
add facts without regressing established message/receipt/summary bindings.

Positive fixture outcomes use a conservative two-frame evidence boundary: record
the verified outcome, confirm its durability, then append the identical outcome
as a causal confirmation. Replay promotes receipt/summary facts only after this
identical successor, whose publication requires confirming the preceding frame.
An uncertain first publication has no confirming successor and stays unknown on
pure reads/restart; an explicit exact-key fixture reconciliation can finish it.
Upgrades retain previously confirmed facts until their own confirmation. This
uses only the closed trusted outcome entry, not a new JSON mutation or receipt.

Lost/malformed ACK, post-send outcome uncertainty or restart after claim stays
unknown until exact supported fixture lookup. No automatic send retry, new
destination, receiver discovery, exactly-once or continuously fresh delivery claim.

## Validation and remaining gates

Focused tests exercise partial siblings, evidence/source checks, replay/CAS/forks,
time-only dedup and expiry, attempt drift, competing dispatchers, restart, local
durability uncertainty, lost ACK/outcome, reconciliation, limits and pure reads.
Run current coordination guard regression and packet regressions separately; old
test totals do not validate new bytes. No real provider/session/native tests.
Actual parent identity/endpoint/consent, controller lifecycle integration, native
transport and completion-to-user qualification remain separate later gates.
