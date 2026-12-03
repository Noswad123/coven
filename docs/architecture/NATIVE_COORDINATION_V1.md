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

## Trust Boundary

`types.rs` contains untrusted closed data, including the typed six-operation
request sum, receipts and exact journal frames. Serialization and valid hashes
do not provision authority. `TrustedCoordinationCaller` and
`SelectedBatchAuthority` have private fields, no deserializer and only
crate-internal typed trusted-host provisioning. There is no installed policy,
public authorizer implementation trait, actor-name constructor, native flag,
generic JSON capability factory or import-success placeholder.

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

ARC-0036 owns native import, consumption, semantic horizons, review and human
decisions. This component has no import or service verbs. There is no production
way to fill the reducer's native facts, candidate or consumption state. Those
missing facts block dependency gates. Admission also refuses without a current
effect-specific consent capability; historical registry/profile data is not
consent. Reducer-only predecessor fixtures are explicitly test-only and are not
an integration success. No automatic consume, exclude, review, acceptance,
retry or native qualification is performed.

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
than 512 KiB. The remaining row/attempt fields are bounded scalar/ref projections,
not expanded source checks, manifests or composition vectors. This leaves room
for four full accepted claims without truncating any C Row. Request and frame
ceilings remain unchanged at 256 KiB. Public-mutation tests retain four ~96 KiB
claims and read all four complete rows through both progress APIs.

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
second 1 MiB. ARC-0036 must pass that reserved result ownership into its eventual
artifact integration; the existing ARC-0035 materializer is not an automatic
native-result importer and still refuses directory adoption.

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
This is not a claim that ARC-0035 raw stores
can reopen/adopt their directories or that ARC-0036 is complete.
