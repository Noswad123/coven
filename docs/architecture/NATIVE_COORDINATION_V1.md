# Native Coordination V1

ARC-0034 adds a bounded metadata authority under
`state/coordination-native-v1`, using `coven.coordination-native.v1` (K).
It does not change fixture coordination v1, pilot hashes or native-delivery C
schemas. Source basis: Coven `5f9bd8ff0a8d600d6ee820919e078560a873d84b`.
Prerequisites are the accepted ARC-0033 profile/evidence component at Coven
`48d823eb3011100c1fe8ca68761aa6ded5206065` and Djinn
`c7d8f61fcde0dc7dae7e47fa022d46d2a24e630b`, and ARC-0035 at the source basis.
Each integrated candidate requires independent review and focused QA; component
checks are not native qualification or effect authorization.
The ARC-0036 import and semantic-service extension is based on Coven `078a5350` plus the
parent-approved historical-receipt prerequisite, without changing proof constructors.
The subsequent [native reporting integration](NATIVE_HANDOFF_REPORTING_V1.md) projects
only currently applicable decision Refs, retaining complete immutable history. Its
private, nonserialized K reporting snapshot binds the actual Basis to a conservative
inclusive material-time window captured in the same projection evaluation. This
volatile metadata adds no public/stored fields or execution authority.

## Historical Receipt Verification

The parent-approved ARC-0036 prerequisite correction distinguishes audit-only
receipt lookup/current data from observation/result proof selection. Historical
receipt verification permits a later unselected admission/cancellation in that
audit data, without changing the exact historical source-manifest binding or
stable ProofKey. Receipt verification neither establishes nor clears explicit
observation/seal history. Immutable selected receipt history and causal floors,
including rejected receipt revisions, remain enforced.

The verifier still performs Result reads, wire read/lookup validation, selected
positive admission B/P/context/inputs/native identity checks, verified seal and
raw-result ownership/transcript checks. Receipt output has null seal/result
fields and no result bytes. Observation/result selection checks are unchanged.

`src/coordination/native/tests/historical.rs` covers the original composer
reservation after admission using actual selected handles and a freshly
provisioned historical profile after dropping the original proof/profile.
Focused `native_profile` tests additionally cover admission/seal/later-cancel
stable receipt keys, audit-only history, strict non-receipt refusals and integrity
failures. These are verifier component tests, not K import/source/materializer
integration or ARC-0036 acceptance by themselves. The implementation sections below
describe the bounded K integration, separately cleared by independent source review
and focused QA; production enrollment and qualification remain separate gates.

## Trust Boundary

`types.rs` contains untrusted closed data, including the six controls, import,
consume/exclude/verify/human-decision payloads, receipts and exact journal frames.
Serialization and valid hashes
do not provision authority. `TrustedCoordinationCaller` and
`SelectedBatchAuthority` have private fields, no deserializer and only
crate-internal typed trusted-host provisioning. There is no installed policy,
public authorizer implementation trait, actor-name constructor, native flag,
generic JSON capability factory or import-success placeholder. Public raw `apply`
refuses import and semantic operations even when their metadata and hashes are valid.

Batch approval explicitly covers all four C roles, owner, source/rule
completeness, action/audience constraints, applicability and verifier separation.
The approved Batch/AuthorizedVector and role pins are immutable. Historical
batch capabilities must be selected again when reopening history; retained
metadata cannot mint them. Workspace, ledger epoch and selected root identity
are revalidated under the supplied matching guard. No operation initializes a
ledger. Lock acquisition waits at most three seconds.

New-key declaration/finalization uses actual ARC-0033 `NativeProfile` and
ARC-0035 `ResolvedSources`, `SourceCheck` and `SourceResolver` capabilities.
Profile validation may invoke native reads, so it runs with NO workspace guard,
between two guarded keyed/CAS checks. The actual checked profile capability
identity is compared again under the guard;
an equal serialized profile DTO cannot substitute a different selected capability.
Every registry lookup uses that actual outside-validated capability, without
resolving another profile through the host. The selected identity is checked
again after all source/inventory callbacks and before publication. A changed
selection refuses the call without appending a decision.
Original-registry lookup is immutable and can occur under the guard. Source
callbacks must be bounded local selected reads
without nested acquisition or runtime I/O. They retain original check snapshots
and horizons, and validate live bytes/generation without extending old checks.

## Slots And Effects

Contributors declare a concrete selection. Composer/verifier declarations may be
pending with null selection; a concrete declaration requires the same current
dependency and source pins at its initial or linked assignment revision.
Finalization computes and validates the safe target
revision before preparing source data, then installs target packet/manifest/check
pins together. Composer vectors use that target composer revision. A verifier's
packet/check revision is its own target; its consumed vector retains the
composer revision. Finalization leaves the reservation receipt R, native IDs and
capacity unchanged. Any admission/cancellation decision, including rejection,
unknown, seal or terminal observation closes selection. A fresh key cannot
finalize twice; an exact original key can replay its original decision.

`prepare_effect` freezes canonical original pilot request metadata and holds
eight frames/2 MiB per operation, plus 1 MiB result headroom for admission. It is
NOT an execution permit, effect claim or native request. A prepared composer
reserve is not an imported reservation: contributor reserve preparation blocks
until an actual imported usable composer reservation exists. Original operation
keys, Caller, operation hashes and reservation bindings are checked against the
actual selected profile registry, not worker-supplied requests. R remains distinct
from admission B and policy P.

ARC-0036 adds `import_native` over actual opaque `VerifiedNativeEvidence` and
explicit typed consumption, exclusion, independent review and human decisions.
Import alone cannot consume, review or accept evidence. A composed result import
establishes an available candidate bound to the vector frozen at composer
finalization, not human acceptance. Admission preflight requires a separate typed,
effect-specific host consent capability; the default refuses. Historical
registry/profile selection is not consent. Reducer-only predecessor fixtures
remain test-only and are not import integration evidence. No automatic consume,
exclude, review, acceptance, retry or native qualification is performed.

## Verified Import

The stable request payload is exactly `{header,proof_selector,proof_key_ref}`;
the stored payload is a closed `EvidenceRecord`, not a duplicate request payload.
Operation-specific loader validation recomputes the stable ProofKey, record and
receipt hashes and replays facts only after a matching causal confirm. Controls
retain their existing request-payload equality and reducer checks. Source-check
arrays retain multiple validated original snapshots for semantic services, while
individual operations still enforce their exact required checks.

Import authorizes the host, looks up the original key/header, drops the workspace
guard, and fully re-verifies opaque evidence using the actual native verifier.
Host `import_profile` selects exact Caller/selector/header/source authority, not
only the ProfileData hash, which omits attempt selection. The actual validated
profile identity is pinned after inventory/materializer callbacks and before
publication. No verifier/native I/O runs under the workspace guard. Lookup
metadata remains DATA; after restart a newly provisioned profile must verify its
selector again. Same-key stable binding comparison precedes fresh CAS, trusted
clock and readiness checks, preserving the original record, audit data, source
snapshots and T1 verification/observation times.

New-key imports require the exact current declaration/revision/profile/source
binding. Null source is allowed only while genuinely pending and without a
successful admission, including one visible in receipt audit data. Exact
historical null-header replay remains allowed after later native admission.
Receipt import installs only the original immutable receipt and its revision
floor, never lookup/current observation, seal, result bytes or freshness. All
receipt floors, including rejections, survive fresh profiles and engine restarts.
Explicit observations/results must cover them, preserve native identity and
monotonic observation time/revision, retain same-revision facts and agree with
terminal/seal bindings in both orders. Availability remains distinct from
consumption or acceptance. Lost/malformed authority produces unknown, not
no-execution evidence.
An explicit terminal observation/result can reconcile an unknown flag only after
causal confirmation and with an observation time no earlier than the recorded
unknown event. Receipt audit data and original-key replay cannot clear it. This
does not create a retry/effect claim; linked rework still requires its separately
approved Caller/vector and current preparation/consent gates.
Linked rework also refuses terminal observations from the future relative to the
trusted request time. Query `max_age_ms` tightens all relevant acceptance checks
and original evidence times, not just the candidate row's local source check.

Import metadata pairs transfer from the exact prepared operation's eight-frame,
2-MiB completion budget, with per-operation usage checked during publication and
history replay. Preparation has no inferred receipt/audit allowance: pilot
rejection text remains unbounded by its schema. `responses.rs` requires a
privately source-qualified, operation-specific `ReceiptResponseBound` before
preparation can succeed. The default host denies it. The attestation binds the
actual outside-validated profile identity, complete source/build/conformance and
store data, exact Caller/operation/original registry request, and producer policy
fingerprint. Neither a mode/label nor an observed small response proves a bound.

The qualified encoder uses an approved finite rejection-code set and the closed
pilot field limits to derive a bound for the COMPLETE canonical lookup reply,
including the original receipt, current audit, selector, Ref and schema overhead.
It validates/encodes output before native decision publication; the selected-read
wrapper enforces the same policy before exporting actual replies to the verifier.
A breach is a conformance/corruption failure, never a no-execution proof. The
controlled producer exercises that encoder before publishing its decision state;
production source/conformance enrollment and wiring remain host obligations.

Receipt preflight encodes the full prospective K request, record, receipt and
stage/confirm DTOs with exact fixed fields and worst-case future identifiers.
The two null receipt/audit placeholders are replaced by the complete attested
response bound, a conservative upper bound on their retained values. No arbitrary
32-KiB guess remains. The 104,083-byte genuinely selected admit regression has an
otherwise valid 81,426-byte negative lookup reply: the resulting actual K stage
is 291,921 bytes and preparation is refused before success. An unqualified producer
is refused even with identical profile labels. Pilot unlimited-reason compatibility
and all K frame limits are unchanged; there is no truncation or schema loosening.

## Explicit Semantic Services

`consume`, `exclude`, `verify` and `human_decision` take normal closed K requests
and distinct privately provisioned `TrustedContributionReview`, `TrustedRunOwner`,
`TrustedIndependentReview` and `TrustedHumanDecision` capabilities. Each binds the
workspace/epoch/root/authority, selected batch and operator, with explicit trusted
authorization of the complete request. None is deserializable or constructible
from an actor name, worker claim or verdict. Historical authorization precedes
keyed replay; current readiness and batch checks apply only to new keys.

Consume requires the exact current completed sealed contribution, current native
observation and trusted source checks, without applicable fail/reject/defer.
Exclusion is an explicit owner decision retained in the C vector; it does not
satisfy unchanged requirements. Consumption records retain their exact payload,
operator, trusted time, sorted source-check Refs, original evidence time and
inclusive horizon. Current contributions refer to those immutable records; all
prior consumption and decision records remain in the causal history.

Composer finalization freezes the exact consumed/excluded C vector at the target
composer revision. Verifier packets/checks use the verifier's own target revision,
not the composer's. Before verifier finalization or admission, the actual selected
packet must include the full canonical candidate binding in its task question,
the exact candidate artifact, unchanged criteria, independent evidence and
dependencies, a fresh-context requirement and the exact producer-attempt vector.
A passing review additionally requires actual imported verifier admission context,
fresh completed native evidence, and different Caller, attempt, session, task and
context from the producers. A negative/deferred assessment can bind a known
consumed input without promoting it to the composed candidate.

Positive records use the minimum of ALL original relevant check horizons,
original native observation plus run freshness, consumed-input horizons and the
supporting pass horizon. Future checks block; endpoints are inclusive. Live
ARC-0035 resolvers validate selected bytes, identities and applicability generations
without replacing the retained snapshots. Capability identities are checked again
after authorization/source callbacks, before publication. Each retained fresh
snapshot and its resolver/resolution/check identity pin come from the SAME lookup;
there is no separate second lookup used to construct a record. An A-to-B-to-A
selection race on the second fresh lookup aborts without publication, while a
stable B selection retains and pins B's exact timestamp/horizon. There is no native I/O
or native verification under the workspace guard.

Acceptance requires the exact latest applicable passing review and retains ALL
of that pass's original source-check snapshots, including its candidate check;
a refreshed candidate check cannot substitute for it. Negative/deferred decisions
retain bindings but have empty source-check Refs and null horizon/evidence fields.
Any subsequent pass/fail/defer supersedes prior acceptance. Supersession uses
causal operation order, not only record Ref equality: distinct requests can have
identical content-addressed records. Refresh never renews an old consume, pass or
acceptance. New authorization and a fresh operation key are required; changed
consumption Refs invalidate an older candidate's frozen input vector.

The loader validates each operation's exact stored shape (`ConsumptionRecord`,
`DecisionRecord`, or the exclusion payload), request/record/hash/receipt bindings,
original checks and deterministic state transition. Stage-only service records
do not become positive state; only the exact original mutator can confirm them.
Fresh-profile/host/budget restart tests use the independent durable publication
witness, not saved process-local ownership or reducer-only positive seeds.

Source snapshots themselves can exceed the aggregate frame limit even when each
individual check is supported. Finalization/admission preflights the required
completion-record shape using actual known original checks and bounded future
identifier sizes. A controlled four-check case encodes 275,992 bytes of source
snapshots alone and is refused before verifier finalization/admission. No check
is truncated, no alternate DTO is introduced, and no native effect is authorized.
The actual complete semantic stage is also size-checked before entry creation.
Unknown future seal/artifact/operator identifiers use maximum canonical ASCII
escaping (128 control bytes may encode as 768 bytes), not backslash-only padding.
A separate near-boundary regression has source snapshots below the frame ceiling:
the former padding predicts 261,864 bytes, while worst-case padding requires
264,424 bytes. Verifier finalization/admission is refused before effects.

## Causal Publication

Every decision, including rejection, retains its exact request, record, check
snapshots and receipt in a stage frame. A matching causal confirm is published
only after exact stage durability confirmation. Positive reducer state is applied
only through that matching confirm. No generic successor confirms a predecessor.
A pending stage blocks other keys; only the identical original mutator can
confirm it. Same-key changed complete operations conflict before CAS/clock or
readiness. Exact replay retains original success/rejection, record and timestamps.
Fresh keys require exact journal revision and nondecreasing trusted time.

Frames are canonical, contiguous, hash-linked, authority-bound and replay-checked.
Journal reads reuse managed no-follow regular-file storage reads, not the source
reader's single-link rule: a crashed hard-link publication can leave an inert
temp linked to a final frame. That temp remains charged and is never promoted
or automatically removed. Causal history plus trusted durable inventory, not
matching file bytes or link count, establishes journal mutation ownership.
Reopening checks the actual selected ledger workspace/epoch/root, approved
historical batch pins, schemas, chronology, record/request/receipt bindings and
stage/confirm causality. Inert temps are never promoted. Native fact origin is
never inferred from a PID, a receipt DTO, matching bytes or filenames.

`lookup`, `progress` and `progress_with_guard` do not create directories, sync,
confirm, repair or initialize anything. Foreign guards reject. Progress uses
exact C Row shapes and four AttemptViews, including absent/pending slots and
negative source diagnostics. Unestablished origin stays unestablished. Every
view is read-only with `dispatch_authorized=false` and
`native_run_qualified=false`. Selection references are diagnostic metadata, not
dispatchable packet bodies or permissions.

Progress responses have a separate 1 MiB ceiling, matching C's existing response
ceiling. A claim occurs twice in its <=256 KiB stage (request and stored record),
so each accepted claim is smaller than 128 KiB encoded and all four are smaller
than 512 KiB. Four closed pilot observations add less than 64 KiB, allowing JSON
escaping of 128-byte IDs; the remaining fields are fixed enums, Refs, digests and safe
integers. At most 128 decision operations can fit the 256-frame journal; their
fixed 64-byte hash Refs appear at most twice each across the four rows, adding
less than 40 KiB. Identical record content produces a single Ref in these sorted
sets, without deleting any operation from history. Two full exclusion reasons
add less than 192 KiB including worst-case JSON escaping. The remaining bounded
row/attempt bindings and diagnostic fields fit within 64 KiB. The aggregate is
below 872 KiB, not expanded source checks, manifests or composition vectors.
These are scalar/ref projections. This leaves room
for four full accepted claims without truncating any C Row. Request and frame
ceilings remain unchanged at 256 KiB. Public-mutation tests retain four ~96 KiB
claims and read all four complete rows through both progress APIs. The import
fixture additionally uses actual causally confirmed reserve/observation imports
for all four roles, maximum-length native IDs, composer-before-fanout ordering,
and full large claims. The semantic fixture additionally fills the supported
frame budget with distinct retained decision Refs, four approximately 120-KiB
encoded claims, maximum-length escaped native IDs and two full escaped exclusion
reasons, then checks both progress APIs with all four rows and no truncation.

## Shared Accounting

All K writers share ARC-0035's `ArtifactBudget`. There is no independent journal
counter or replacement budget provisioned by the facade. Requests and encoded
frames are bounded to 256 KiB; accounting bounds are 256 final/reserved frames,
16 temps and 64 MiB retained/reserved bytes. Global stop/unknown headroom is
separate: 16 frames/8 MiB, available to explicit unknown recording rather than
ordinary work. No denial or exact replay consumes an additional operation hold.

Typed reservation tokens charge actual encoded stage/confirm bytes before entry
creation, with temporary bytes charged separately before each publication.
Successful publication transfers the reservation once. Definite pre-creation
failure restores the new charge; post-creation failure and uncertain publication
hold reservations. Only positive cleanup releases temporary occupancy. Dropping
a token releases its process-local lease, never its underlying reservation.
Existing reservation transfers can publish result bytes without reserving a
second 1 MiB. Import passes only the actual verifier's `result_bytes`, exact raw
Ref/count/hash, selected generic store and shared-budget reservation to the
materializer. Temporary space is separately charged. Pre-creation failure
preserves the original hold; post-creation uncertainty retains ownership and
charges. Already published leaves are confirmed without transferring twice.
The generic artifact descriptor still grants no native provenance.

The controlled four-role consume/pass/accept flow uses 78 journal frames and
118 actual-plus-reserved frames, four owned raw leaves, and zero inert temps.
In the correction run it retained 214,551 bytes and reserved 29,221,440 bytes
(29,435,991 bytes total); these byte figures are fixture/path-specific.
The real linked-verifier rework case uses composer revision 2 and verifier target
revision 3, with 86 journal frames and 132 total frames. Both retain the entire
16-frame/8-MiB global stop reserve and remain below the 64-MiB shared byte ceiling.

An immutable `BudgetInventory` is DATA, not restart proof. Mutation requires a
trusted `InventoryHost` to validate complete durable ownership records against
the selected root/workspace/epoch/authority and verified history tip. Causal
history supplies actual journal bytes/frames, outstanding operation holds,
remaining stop headroom and pending confirm requirements. Inert journal temp
occupancy is charged conservatively, never adopted. The host must additionally
account all artifacts, external temps, failed/unpublished writes and uncertainty,
and identify unsettled visible publications. Unknown/incomplete/inconsistent
inventory blocks new mutations. Original-key explicit confirmation may settle
only its own identified bytes/reservations. Authorized historical reads remain
available without complete inventory.

No production durable external-artifact inventory provider is installed. A host
must supply one or refuse mutation; a fresh zero budget or a process-local saved
snapshot cannot stand in for it. Controlled restart tests use an independent
persisted owner catalog and I/O witness outside K. They record actual selected
file identities, exact history tip, owned artifact inventory, temporary charges,
publication/sync outcomes and unpublished holds. Reopen drops the old engine,
profiles, host and budget and provisions a fresh caller from those records.
Whole-pair journal truncation, changed tip, omitted artifact ownership and
unresolved unpublished writes block mutation while historical progress remains
pure. Separate live-handle lease tests are not restart proof.
`ArtifactStore::restore_owned` is a separate typed crate-only known-ownership
seam. Its independently selected durable inventory host must approve the exact
workspace/epoch/authority/root/directory/leaf identities, complete frozen refs
and counts, causal history tip, budget and publication outcomes. Serialized
catalogs, hashes, names and scanning cannot alone authorize it. Ordinary store
provisioning still refuses every existing directory. Controlled import restart
tests use preselected raw-leaf intent and an independent publication/sync witness,
drop all old profiles/engines/budgets, and restore only that witnessed ownership.
The bounded K import and semantic component cleared independent source review and
focused regression QA on 2026-12-03. This is controlled component acceptance. No
production inventory/provider selection, foreground controller permission or
native run qualification is installed or implied by these controlled tests.
