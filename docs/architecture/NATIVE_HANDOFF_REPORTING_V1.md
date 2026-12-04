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
permit. A separate reconcile subsequently performs N reads.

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
receiver turn, or repair a projection. Reconcile cannot settle a pending stage.
Receipt acceptance is separate from scheduling, observed/failed turn, publication,
and projection presence. Older status revisions, changed immutable receipts or
publications, and rewritten terminal turns cannot replace retained facts. Missing
or mismatching projections do not erase received/published history.
An unavailable socket status does not require the authenticated source's retained
status to be absent: exact receipt/native-message/event verification can issue
receipt-only Evidence with `status:null`. Previously retained status evidence stays
in the intent's immutable evidence-reference history.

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
