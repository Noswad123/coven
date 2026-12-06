# Native Handoff Reporting V1

## Implementation Status

The bounded ARC-0037 component cleared independent source review and fresh focused
QA on 2026-12-03. This is not native qualification, receiver enablement, or authorization
for provider traffic.
Manual/fixture `coven.handoff-reporting.v1` behavior is unchanged.

Implemented boundaries:

- Actual guarded K progress to complete C.Report derivation.
- Current K decision-ref projection, preserving immutable decision history.
- Deterministic, nontruncating `actionable-v1` diagnostic rendering.
- Closed J DTOs, request/frame validation, and separate J hash domains.
- A private durable causal J journal with independently persisted controlled-host
  ownership records, exact-key stage confirmation, and permanent material-key fencing.
- A private actual nonblocking Unix client with bounded, abortable receive,
  lookup/status exchanges and independent source/grant/read-authority checks.
- Live-only, non-Clone, nonserializable dispatch permits from newly confirmed claims.
- Source-checked receipt/native-message/event/status/publication evidence and
  separate durable outcome recording and explicit historical reconciliation.

Production ownership/source/caller enrollment is intentionally absent. In particular,
matching JSON, actor labels, socket credentials, and Ref hashes cannot provision
these private capabilities. Controlled component acceptance does not establish actual
Djinn interoperability; later integrated candidates need their own review and QA.

## Facts And Reports

`handoff_reporting::native::derive_report(root, query, sealed_caller, guard)` calls
the actual `coordination::native::progress_with_guard` with the supplied existing
guard, then obtains `.basis()`. It does not deserialize worker progress or acquire
a nested workspace lock. K's source callbacks remain bounded local reads.

K selects decision refs using retained candidate/vector/revision bindings,
original inclusive horizons, local source pins, and causal decision positions.
Expired, superseded, or inapplicable refs are removed with deterministic blockers.
Negative/deferred decisions retain their negative binding semantics, not invented
positive expiry horizons. An identical-hash later PASS invalidates old human
acceptance until a fresh human operation. History is never rewritten.

The renderer includes every complete row, composition reference, global blocker,
and next gate. JSON-string encoding keeps worker text inert. A rendered report
above 65,536 UTF-8 bytes is refused, never truncated. The policy is fixed to
`each_material_change/actionable-v1/65536`. C/basis hashes the complete Basis;
C/summary-key hashes `{batch_ref,basis_sha256,summary_policy}`; C/report hashes the
complete Report. Raw text hashes remain separate identities. Query time and raw
journal revisions are not inserted into Basis.

## Material-Time Snapshot

Final release uses private `KReportingSnapshot` data from
`reporting_snapshot_with_guard`, not a second public progress query. Shared K input
validation performs one authorized history/inventory load and one actual projection.
J's `derive_snapshot` renders that exact snapshot Basis. Public Progress, Query,
Basis, requests, hashes, and stored frames are unchanged; the snapshot has no public
constructor, Clone, Serialize, or Deserialize implementation.

The private inclusive window intersects all retained slot SourceChecks and
observations, observation horizons under both query age and state freshness, and
all original consumption/decision times, evidence times, source checks, and ends.
This conservative scan includes supporting records even when semantic validation
exits early. Future starts cap the window at `start - 1`; inclusive ends cap it at
the end itself. Already reached boundaries do not keep stale diagnostics from
having a useful window. Arithmetic caps at SAFE without overflow.

An evaluation-scoped source table retains each actual resolver/resolved/check tuple
and row/semantic validation outcomes for its Caller/revision. Live typed check
times come from that same tuple, never a second lookup which could substitute a
longer horizon. Reporting applicability and acceptance share this capture; semantic
mutation `live_record`/`pin_sources` authorization remains unchanged. Refreshed live
checks cannot renew original decision or support horizons.

Unbounded callback failures, invalid live checks, or unavailable accounting leave
diagnostics readable but the material snapshot unavailable for dispatch. Positive
live selection is covered by its typed source horizon and the separately captured
private selection latch. Additional host time-dependent conditions must be covered
by that horizon or synchronously invalidate the captured latch; they cannot be
inferred from labels. This is not atomic filesystem or hostile same-UID protection.

After all owner/channel callbacks and socket checks, dispatch derives the guarded
snapshot, compares its Report with the frozen intent, checks captured latches and
cancellation, then uses the last callback-free consent clock as the material-window
time. Release requires `query_at <= final_now <= valid_through`. K ends are inclusive;
consent expiry remains exclusive. No arbitrary callback follows these checks.

## Journal Data

J is `coven.handoff-report-journal.v1`; its storage location is
`state/handoff-report-journal-v1`. It is not manual/fixture storage.

The closed Request operations are `prepare`, `claim`, `reconcile`, and host-only
`record`. Decoding `record` is data validation, never host authorization. Required
nullable fields must be present. Parsing rejects duplicate keys, nonprofile
numbers, unknown fields, and oversized canonical request/frame representations.

J domains are exactly request, receipt, record, frame, intent, claim, and evidence.
`H_J(kind,p)` hashes the UTF-8 domain prefix followed by canonical JSON. Ref id and
sha256 are the resulting digest. Record contains `{request,intent,evidence}`;
Receipt is outside Record. Receipt's record_ref hashes the complete Record, so
record/receipt/frame identities are acyclic. Immutable intent_ref hashes exactly
`{report,receive}`, not mutable Intent state, claim, or evidence refs.

Frame validation checks stage/confirm field combinations and local identity
relationships. The journal separately checks causal revision/previous-frame/request
relationships, monotonic time, state transitions, and retained evidence history.
No public wire value creates a trusted caller, channel, verified-evidence capability,
or permit. Raw `record` requests are never a public evidence-issuance API.

## Publication And Ownership

`native/journal.rs` publishes immutable numbered frames using temporary files,
file sync, hard link, and directory sync. Confirmation syncs the exact observed
stage before publishing its confirm frame. Pending stage or uncertain confirm
blocks all other keys. Exact original request replay precedes fresh CAS/time and
returns the original success or rejection. Changed complete request bytes conflict.
No replay, pending confirmation, reopen, or metadata read can issue a permit.

Controlled enrollment creates a separate host-owned immutable catalog and durable
inventory outside the workspace. The catalog binds root/directory identities,
workspace/epoch, authority, and ownership-directory identity. The inventory retains
the exact history tip, owned file identities/counts/raw hashes, actual temp entries,
unpublished holds, publication uncertainty, and outstanding reservations. Reopen
reads these independent files and checks all journal entries against them; deleting
a complete stage/confirm pair is not an empty store. Unknown entries, missing owned
files, replaced directories, and unresolved unpublished writes fail closed. Missing
authority never initializes. Reads do not sync, confirm, repair, or adopt files.

First accepted Report/Receive is frozen for its logical summary key. New request
keys, owner generations, consent, destination, or transport correlation cannot
rebind it. A source-basis change requires a genuinely new material key; the old
intent is never rewritten.

`pending_request` is an authorized, effect-free library helper exposing only exact
retained original Request DATA. The caller must explicitly resubmit it through the
original mutator. Confirmation returns stored facts only, not renewed consent or a
permit. A separate reconcile can subsequently perform N reads; a pending reconcile
which already retained verified evidence needs only its original confirmation.

### Budgeted Publication

2026-12-05 full-candidate review found a separate P1 in publication, not in
single-decision reconciliation: `apply_with_budget` checked only around `append`,
while inventory saves and frame write/sync/link phases could continue after a
returning callback closed the original stop gate. The same optional CallBudget now
reaches append, ownership persistence and each confirmation-I/O callback. Checks
precede potentially blocking phases and follow callback returns before another
phase starts. None-budget callers retain the original publication barriers and
frame-only fault injection; budgeted tests can also inject inventory I/O faults.
No timeout, barrier, wire shape, authority constructor or N receive path changes.

Owned temporaries are closed/unlinked even after stop. Cancellation never starts
another inventory sync or rollback save to clean up metadata. If publication has
already begun, the previously persisted hold/temp charges remain conservative:
a linked frame may be unknown rather than a readable pending stage until exact
ownership/durability can be established. Such an unresolved hold is not automatically
repaired, refunded or adopted, and blocks new operations. When stage inventory is
already durably retained, only explicit original-request confirmation returns data;
it cannot issue a permit. A confirmed claim encountered after stop is likewise data
only. Stopping after file sync during confirmation cannot start its directory sync.

Inventory replacement marks the live opaque owner uncertain before replacement
and clears that fence only after a successful directory barrier. An interrupted or
failed replacement barrier cannot be upgraded to a durable native outcome merely
because complete-looking inventory bytes are visible. The fence travels with the
existing owned store; reads and mutations fail closed without dropping reservations.
A successful barrier followed by stop can expose retained pending/confirmed data,
but the stopped call still fails and never releases its fresh claim secret.

## Unix Transport

The private transport uses `AF_UNIX` sockets created with `SOCK_NONBLOCK` and
`SOCK_CLOEXEC`, including for connect. Owned descriptors close on every return.
There are no helper threads, detached tasks, retries, proxies, or prompt fallback.
Poll waits are at most 10 ms and are bounded by one shared deadline, capped at
five seconds. An irrevocable owner stop gate is checked before/after waits and
I/O. Filesystem/kernel stalls are not claimed to have a universal wall-clock bound.
Dispatch-side WorkspaceGuard contention uses zero-time existing-lock attempts and
at most 10-ms pauses under that same cancellation/deadline budget. It does not start
a fresh three-second lock timeout. A preempted exchange returns without acquiring
settlement locks. The confirmed claim remains fenced for explicit reconciliation;
even a received ACK is not presented as durably settled if settlement cannot finish
within the remaining budget.
Settlement also checks the same budget between stage and confirm. Preemption after
an exact stage leaves it pending; only explicit exact-key confirmation can settle
that data, and confirmation cannot recreate a live permit.
Reconcile checks the budget before authorization callbacks, uses the same bounded
guard acquisition, and carries it through replay and stage/confirm publication.
Outcome-recording calls also require an explicit budget; read/reconcile settlement
uses the original call budget, not an implicit three-second lock wait. An already
stopped reconcile performs no callback or write. A pending stage blocks every new
key; exact original-key confirmation under historical authorization returns data
only and performs no N receive or other effect.

Selection pins canonical, symlink-free paths, directory/socket device and inode,
socket privacy, private socket-parent ownership, expected Linux peer UID/GID,
runtime identity, configuration/connection hashes, and a profile reference.
Peer PID is not treated as parent or native-source authority. Host source approval
is mandatory and separate from DTO validation. `OperatorNative` enrollment is
unavailable, even if a controlled peer supplies matching JSON and identifiers.

Historical lookup/status requires a host-installed full ReadAuthority with an
exact selector, receiver, delivery key, binding, generation, and validity interval.
The authorization reference is data, not a bearer token. Authority and live channel
checks run again after connect and after reply. Native requests and replies use
the actual strict N codec, including terminal LF, the 512-KiB frame ceiling,
method/result matching, correlation ID, and selected runtime checks.

The read entry point still refuses receive. The separate receive entry point
requires an actual moved live permit, not a boolean or callback assertion. Permits
contain a fresh OS-random secret; only its hash is journaled. They also bind the
original private caller/channel instances and owner generation. Dropping a permit
forfeits dispatch permanently.

Connect and owner/channel readiness callbacks, including socket/peer checks, run outside
WorkspaceGuard. The release path gathers private owner/channel selection snapshots,
then acquires the guard within the original call budget, verifies the confirmed
claim, and derives the actual guarded K report last. After K callbacks finish, only
pure captured-latch and fresh-clock grant-expiry checks run before consuming the
permit. There is no arbitrary host callback after this final material validation.
The guard drops before the first socket write. There is one receive,
no retry after partial write, unknown, lost/malformed/oversized ACK, commit_unknown,
or not_found. Dispatch outcomes are recorded separately; uncertain local settlement
does not produce a replacement permit.

`native/release.rs` holds non-wire, revocable live-selection snapshots. Selection,
profile, source, owner, grant, or revocation changes must synchronously close the
original private latch before a callback returns or storage is awaited. Final
currentness checks read that latch and a captured trusted clock directly, not a
new callback which could change the Basis after validation. Snapshot enrollment
is controlled-test-only; missing production coupling defaults to denial, not a
public boolean/numeric grant, JSON capability factory, or renewed selection.

## Evidence And Reconciliation

Selected-source evidence issuance requires independently selected retained native
source data, not receipt/ref equality alone. It validates the complete original
Receive binding, receipt and native request info/text part, exact two-event range
and event payloads, selected configuration/runtime/session, status receipt/turn
links, and Publication raw UTF-8 count/hash/parent/ref/native summary DTO. Source
callbacks default-deny. Native/receiver reads are outside WorkspaceGuard.

Historical N lookup/status uses independently installed ReadAuthority even when
original execution consent has expired. It cannot send, refresh consent, claim a
receiver turn, or repair a projection. A new reconcile cannot settle a pending stage;
only exact retained original request replay can confirm its already-staged data.
Receipt acceptance is separate from scheduling, observed/failed turn, publication,
and projection presence. Older status revisions, changed immutable receipts or
publications, and rewritten terminal turns cannot replace retained facts. Missing
or mismatching projections do not erase received/published history.
An unavailable socket status does not require the authenticated source's retained
status to be absent: exact receipt/native-message/event verification can issue
receipt-only Evidence with `status:null`. Previously retained status evidence stays
in the intent's immutable evidence-reference history.

### Single-Decision Recovery

ARC-0038 recovery freezes the exact intent, selected binding and independently
validated J inventory under WorkspaceGuard, drops the guard for authorized N
lookup/status and selected-source verification, then reacquires under the same
unchanged five-second CallBudget. Before publication it revalidates exact inventory,
CAS/time, binding and evidence history. Found proof updates Received and retains its
Evidence Ref in one causal Reconcile Record and one stage/confirm pair. The request,
record, evidence, hash domains and transport correlations have no new wire fields.
The trusted journal path takes the actual opaque VerifiedDeliveryEvidence, not raw
JSON or an Evidence Ref. Source/runtime callbacks and socket I/O hold no J guard.

The existing controller's explicit Record continuation returns the opaque proof's
already-committed reconcile result after historical authorization and exact retained
receipt checks; it does not stage another decision or retain a second request key.
Exact reconcile replay returns original stored data without new N reads. Denied,
malformed, stale or preempted reads append nothing. Authorized NotFound may record
an unchanged intent, never Received or a renewed claim/permit. Budget expiry after
the source read prevents late publication; expiry after Stage leaves an exact-key
confirmation fence. CAS races fail without appending duplicate facts or denials.

Historical timing failure remains evidence: independent QA session
`ses_db84f2b96ffe6ykmLm0mhBUk9N` measured mode 1 reconcile 3.332 s plus separate
record 1.757 s, totaling 5.089 s and exceeding the original budget. Serial passes
did not close that failure. This scoped optimization does not complete ARC-0038:
the four-role pipeline, owned reporting lane and timing qualification remain open.

2026-12-05 scoped validation on `021a627` plus the current WIP: two fresh normal-debug
test processes each passed all 56 `handoff_reporting::native::` tests with
`--test-threads=2` (the original 51 plus five new regressions), in 30.00 s and
29.91 s. Both used offline/locked Cargo, two build jobs, installed dependencies and
system OpenSSL under the shared validation flock. Strict library Clippy
(`-- -D warnings`), scoped rustfmt and whitespace checks passed.

| Recovery | Process 1 Single Decision | Process 2 Single Decision | Total Including Replay/Continuation Checks |
| --- | --- | --- | --- |
| Mode 0, acknowledged receipt | 473.157 ms | 475.991 ms | 1.210 / 1.216 s |
| Mode 1, lost ACK then Found | 352.887 ms | 335.544 ms | 0.890 / 0.874 s |
| Mode 9, lost ACK and unavailable status, retained source Status Some | 338.487 ms | 331.634 ms | 0.865 / 0.851 s |

Private EvidenceIo counters assert exactly two published frames and three frame-directory
confirmation/sync calls per successful decision. The Record continuation retains no
second request key. Additional cases cover source callbacks without WorkspaceGuard,
post-source cancellation/deadline with zero publication counters, exact binding,
forged receipt and opaque native DTO denial, NotFound preserving the spent claim,
CAS races, and pending verified-evidence confirmation under historical authority.
Existing monotonic-status, immutable-publication, projection-loss, corruption,
capacity and permit regressions remain in the same two-thread runs.

An earlier implementation run passed 50/51 and failed the stage-preemption test's
750-ms whole-call assertion, which included the newly preceding N read and durable
Stage. That assertion now measures response from the actual injected stop; other
contention bounds, all call budgets and the five-second cap are unchanged. This is
not a hidden timeout increase or a filesystem wall-clock guarantee. Both unique
Btrfs-backed test roots, including the failed run, were removed after waiting for
children and checking process-group absence. The shared parent lock was retained.

Publication-budget validation of the later WIP added four actual NativeReporting
regressions covering 15 cuts: inventory temp/write/file sync/directory sync, frame
temp/write/file sync/link/directory sync, final stage-inventory write/barrier,
confirmation file sync, final confirm-inventory barrier success/uncertainty, and a
write callback returning an error with stop. All four focused tests passed with two
threads in 4.47 s. Every trace had zero subsequent I/O phases except mandatory temp
cleanup, zero permits and no leaked temporary paths. Linked targets were retained;
unknown states neither rolled back nor advanced. Exact durable pending confirmation
and confirmed replay remained data-only. The existing fault/capacity tests passed.

The subsequent complete two-thread J run was **61/63, not green**, in 99.12 s
(the preceding 59 tests plus four new tests). Two existing tests failed at their
initial five-second dispatch, before status reconciliation, with
`native_reporting_deadline`: `unix_reconcile_derived_owner_loss_unknown_preserves_observation_and_received_history`
and `unix_reconcile_higher_revision_cannot_revert_scheduled_to_claimed`. They were
not retried into a green result or given a larger deadline. Recovery modes 0/1/9
still completed one decision/two frames in 479.470/354.238/334.075 ms respectively.
Strict library Clippy passed separately. Scoped formatting and whitespace checks
also passed. An initial compile attempt needed a test-only qualified WorkspaceGuard
name; it ran no tests. All three unique Btrfs run roots (including both unsuccessful
commands) were removed after child reaping and process-group absence checks. The
shared parent lock was retained. These results do not close timing qualification,
the full ARC-0038 candidate review, or any production/native-delivery gate.

Scheduling and observation are monotonic facts, not just revision numbers.
Higher revisions cannot return waiting-idle to intent, scheduled to claimed, undo
a blocked decision, or unobserve a turn. Derived owner-loss unknown views preserve
previous scheduling/observation latches and claim/turn identities. Independently
verified terminal proof can resolve an unknown view without reissuing a permit.

## Capacity

Before effects, exact encoded prepare and bounded remaining-outcome envelopes fit
the 1-MiB request/frame, 16-MiB metadata, 256-frame, 64-intent, and 16-temp limits,
with protected remaining-outcome capacity. The deliberately conservative reservation
is ten full 1-MiB frames at prepare, leaving eight after claim. This is an upper
bound on retained intents, not a promise that 64 maximal reports fit concurrently.
The pending confirm and publication-temp reserve is durably retained separately.
Inventory metadata and its atomic-replacement temp are charged using complete
maximum encoded inventories, not an assumed 32-KiB response allowance. Definite
pre-creation rollback restores the prior inventory; post-creation uncertainty keeps
ownership and charges. No pruning or automatic unknown-reservation release exists.

`native/bounds.rs` encodes the complete maximum future Record/Intent/Claim/Evidence
frame, including maximum JSON escaping, full Publication, and 256 hashed evidence
Refs. Every accepted intent also passes a separate complete lookup-view bound of
1 MiB. Standalone valid C/N data may be unrepresentable in J; it is refused before
effects, without truncating text, rows, or references. Exhaustion preserves prior
readable facts and does not create a dispatch permit.

## Remaining Gates

Controlled Unix peers and persisted source fixtures test the scoped client/journal
path, including real guarded K fixture construction through a cfg(test)-only bridge.
They are not actual receiver qualification. Actual Djinn interoperability,
production enrollment, selected parent/session binding, receiver installation,
and provider permission remain separate later gates, including ARC-0040. Documentation
navigation is integrated; later runtime/host integration needs fresh review and QA.

At the predecessor revision, the parent corrected the K projection-test expectation to one current
human-decision reference while preserving four immutable decision records, and
reported all 62 K tests passing. That prerequisite fix is no longer a reporting blocker.
The previous reporting correction did not edit K or its test bridge. The four findings
from review `ses_dc0815ac8ffecg5RGwqUOijzkm` are addressed by focused dispatch,
receipt-recovery, and selected-source Unix reconciliation regressions. Focused
green checks at that stage were not acceptance; independent rereview found two
additional P1 gaps before the final candidate was cleared.

The subsequent two P1 corrections add the parent-approved private K material-time
seam and budgeted reconciliation/outcome recording. The narrowly owned K snapshot,
reporting-only source capture, and test bridge now change; semantic mutation rules
and public/stored protocol shapes do not. Focused regressions advance a controlled
clock inside actual K source callbacks across earlier source and decision expiry,
prove inclusive-end/nonzero-lease success, and exercise cancellation through actual
reconcile contention, publication, recovery, and settlement. These are correction
tests, not independent acceptance by themselves. Final source rereview cleared the
bounded component and fresh independent QA passed 282 distinct unit tests, 3 compile-fail
doctests, strict library Clippy and scoped formatting. No production enrollment,
actual parent/channel delivery or native-qualification gate is closed by those results.
