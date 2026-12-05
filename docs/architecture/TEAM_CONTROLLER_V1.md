# Team Controller V1 Components

Status: controlled T foundation, sealed native-effect gateway, bounded worker
pool, executable cleanup/reconciliation unit, private J port and K metadata.
The four-role pipeline remains unconnected.
This is **not** the completed ARC-0038 four-role controller, a production Host,
native interoperability qualification, provider permission, or human acceptance.
There is no operator command or public authority constructor.

## Component Boundary

`src/team_controller.rs` exposes closed Plan, Role, Limits and run/stop/reconcile
Request data. Deserialization does not grant authority. Checkpoints, claims,
handles, Owner records, cleanup scopes, frames and receipts remain private.
The private checkpoint operation cannot be parsed as a public Request.

T uses `coven.team-controller.v1` and `state/team-controller-v1`. Its only hash
domains are plan/request/receipt/checkpoint/frame/handle/claim/owner/cleanup.
Plan.owner_ref is external provisioned run-owner authority, not the subsequently
created T Owner hash. Handles contain no PID, path, job identifier or secret.

The current trusted provisioning and executable bootstrap are test-only. The
production Host selection is default-deny. The isolated test child reconstructs
its trusted fixture selection independently, validates the selected durable
inventory and confirmed start claim, and runs the actual `run_owned` foundation.
It does not reconstruct a capability from public wire data.

## Causal Storage

`team_controller/journal.rs` publishes immutable stage/confirm pairs under an
existing WorkspaceGuard. Every frame is canonical, bounded and causally chained.
A stage alone does not establish a confirmed checkpoint or live permit.

The selected inventory lives outside the workspace. Its catalog binds workspace,
epoch, authority, root/directory identities, persistent batch-lock identity and
the independently selected Plan refs. Its durable inventory records the entire
tip, every selected frame/temp inode and byte hash, unpublished write holds,
remaining outcome allowance and protected stop headroom. Ownership is recorded
before publication. Scanning matching filenames or bytes cannot adopt a frame.
Deleting an entire stage/confirm pair is detected against the independent tip.
Parsed canonical frames may be cached only after complete validation; every load
still rereads the inventory, every selected inode and byte hash, and the causal
tip. The cache is not an ownership witness or a restart inventory.

Pure lookup/status do not initialize, sync, confirm, repair, prune or reclaim.
Unresolved writes retain their holds even if no original-key frame can be found.
Only explicit exact pending-key confirmation may write while a stage is pending;
other keys, including historical mutations and stop, remain fenced. Confirmation
touches only the selected pair, never later unrelated entries.

Original-key replay precedes CAS, clock and readiness checks and never recreates
a StartPermit. Changed request bytes conflict. All retained start decisions,
including pending stages, participate in run/batch/vector uniqueness across keys.
The foundation refuses linked rework entirely; proof-gated linked rework is still
required before the complete controller can support another selection.

Requests and frames are at most 1 MiB, final frames at most 256, metadata at most
16 MiB, and inert publication temps at most 16. Preflight includes the actual
encoded pair, publication duplication, maximal encoded inventory growth, the
encoded remaining Owner outcome and at least 16 frames/2 MiB protected stop
allowance. Unknown holds are not reclaimed. Native claims also reserve encoded
worst-case outcome/cleanup pairs, including the duplicated checkpoint in each
internal request, maximum escaped Ref IDs and future operations/selections. This
is not a fixed 32 KiB or assumed one-MiB allowance. Per-caller durable holds
distinguish outcome transfers from actual usage and avoid reserving the same
cancel sequence again on admission. Definite temporary-creation refusal rolls
back only after proving the selected directory is unchanged; error-after-link
retains its witness and uncertainty.

## Owned Child And Latch

The controlled Host executes an already-open selected test executable descriptor,
not PATH, a shell, an installed binary or a recorded PID. It owns a real Child and
a private Unix socket pair. The child obtains the persistent batch-owner lock,
verifies the confirmed start binding and sends a bounded ready message.

The Host confirms the Owner record before releasing a one-byte execution latch.
An external opaque Host binding is unique to that live scope and privately binds
its selected executable and owned IPC; the Ref alone cannot resolve a process.
The child independently verifies confirmed Owner publication after receiving that
byte. Release and stop linearize under the same live mutex. Stop closes the gate
before journal I/O, waiting or cleanup. Failed readiness, failed Owner publication,
clock regression, expiry or stop-first cannot release the child.

After release, the Host returns the confirmed historical Handle without another
workspace-lock wait or a batch join. The child remains active in its owned scope.
Dropping the scope closes IPC, stops and reaps that exact Child. Historical lookup
never starts a replacement or adopts another process.

Stop publication and owned-process cleanup are independent. A pending checkpoint
can prevent recording stop while cleanup still closes IPC and reaps the child.
Owned-child exit is not native termination evidence. Status derives unknown after
owner loss without rewriting the retained Owner/checkpoint or releasing fences.
Kernel stalls can defeat cooperative deadlines, including the final reap fallback.

The default foreground child still waits for stop/deadline. The separate native
unit is executable with typed controlled capabilities; wiring it into this scope
is the next phase. Generic checkpoint DTOs still cannot install native facts or
claims. Report/vector promotion, consumption/review/human decisions and
`completed` checkpoints are not implemented by this unit.

## Budget And Predecessor Seams

`ControlUnit` retains one absolute monotonic deadline and an irrevocable stop flag.
Its guard acquisition polls without renewing a three-second wait. The cleanup
ledger explicitly describes three initial seconds, four slots with nine serial
three-second units each, one global five-second evidence wait after all cancel
prefixes, two concurrent owned-join seconds, and three final publication seconds:
121 seconds. With 75 seconds admission and nine predispatch seconds, the four-
unknown-slot admission floor is 205 seconds. The unit conservatively retains all
four slots in admission reservations; it does not reclaim unknown capacity.

The private J port wraps the actual NativeReporting service. Permits and verified
delivery evidence stay in J. Preparation, claiming, reads, pending recovery,
dispatch and settlement use the supplied shared deadline/stop budget. Existing J
entry points retain their None-budget behavior. A claim confirmed just before
preemption stays spent and cannot issue or recover another permit.

K's default-deny AdmissionConsent hook returns opaque ConsentSnapshot metadata
from the same concrete consent capability. It binds the actual capability and
profile identities, exact selected request, revision and selection, inclusive
horizon and a private invalidation latch. Exclusive expiry converts to expires-1;
empty, future or unsafe intervals reject. Pins and final checks do not invoke
authorization callbacks. Dropping the generation owner invalidates snapshots.
These snapshots are not T EffectPermits or native execution permission.

Consent issuer identity uses a separate privately allocated, retained Arc token,
not a trait-object data address, vtable, serialized grant or revocation generation.
The identity owner is not Clone or deserializable. Retaining the token prevents
allocation-address reuse while a snapshot exists. A current issuer's identity is
collected before the final pure pin/time/revocation check; that check invokes no
authorization or identity callback. Missing identity is unsupported. A regression
covers distinct non-ZST denying capabilities at the exact same data address, both
without identity enrollment and with an independent identity token.

K now extracts `State::effect_eligibility` and captures the existing semantic
dependency checks' original consumption/source/observation horizons. Its private
`controller_current_effect` reads an exact confirmed preparation Record Ref and
the frozen selected original pilot request, rejects pending history, validates the
actual profile outside the workspace guard, then runs the shared selected checks
and eligibility against current state. It captures source tuples and the same
actual consent issuer, checks final selected identities, and returns private
metadata with a callback-free inclusive time/revocation gate. Historical prepare
replay cannot substitute for this check. The caller must capture fresh time after
callbacks and repeat the current check after a T claim before invoking anything.

The metadata budget alone does not enroll a nested runtime. The controlled Runtime
source uses `ControlledQualifiedReaderSource`, sharing one `ReaderDeadline` across
binding, lookup, result, inspect and re-verification reads. Its existing local
guard probes are zero-wait, not renewed three-second waits. Arbitrary NativeRead
adapters and production enrollment remain unsupported. Kernel/filesystem stalls
can defeat cooperative bounds.

K permits fresh cancel preparation for a retained unknown slot under current
control authorization and the exact historical selected reservation/execution
binding. Unknown is retained, and reserve/admit/rework remain fenced. This does
not create T cancellation authority, a CleanupScope, a cancel invocation or a
termination fact. The T gateway and finite cleanup scope supply the separate
controller layer described below.

## Native Unit

`effect::FrozenEffect` freezes exact confirmed K preparation and original pilot
request. Freeze/T claim share one absolute unit. Claim binds historical Handle,
Caller/revision, pilot Ref/digest, actual profile/store and OS-random secret hash.
Only fresh confirmed publication yields a non-Clone/nonserializable EffectPermit;
replay/confirmation yields data only. Uncertain publication closes the bound live
gate independently of cleanup.

Invocation validates executable/private input, obtains actual fresh K metadata
after T publication/input I/O, then checks owner gate, wall/monotonic horizon,
registry generation and consent without authority callbacks. Only this path can
construct the move-only AuthorizedInvocation required by OwnedWorker::spawn.
Failure spends the permit. Native metadata is never permission by itself.

InternalOperationCheckpoint has no public data-fact setter. Its private mapper
uses ControllerProjection from actual guarded K state after actual native
verification/import. Exact receipt key/digest bindings and K's existing terminal/
no-execution predicates remain authoritative. Before T publication, the K tip and
durable inventory are revalidated under the SAME workspace guard, without native
validation callbacks. stdout/ACK/exit/kill/reap cannot construct this proof.
Verified terminal facts may establish `stopped`, never acceptance or `completed`.

K's approved controller_apply/controller_import_native wrappers carry the same
optional budget through the existing mutator, both guards, replay, publication,
confirmation and settlement. Legacy entrypoints retain None behavior. The private
CoordinationPort selects that existing publisher, not another validator/mutator.
Controlled durable sources use their existing OwnedIo witness and persist its
exact budget/tip within the same unit; SystemEvidenceIo alone cannot maintain that
fixture's independent ownership inventory.

The default-deny controller_selection_snapshot hook captures an actual registry
owner's retained token BEFORE profile/source/inventory callbacks. It binds exact
prepared Ref, effect, profile, historical scope and selection. Qualified owners
close it before covered selection changes/awaits and enroll a fresh stable epoch
afterward. Final checks are callback-free. Tests replace source A with B inside
the final profile callback while returning the SAME profile and consent identity;
the old token refuses it. Post-return invalidation also refuses invocation.
This is cooperative registry coupling, not atomic source-filesystem/native-EOF
currentness. The separately accepted Djinn consent-release boundary is unchanged.

## Workers And Cleanup

The pool owns at most two real std::process::Child values and executes selected
open executable descriptors, never PATH, a shell or a recorded PID. Canonical
input is a bounded private read-only file; creation/EOF follows authorization.
Descriptor sources are copied outside the fixed IPC range before installation.
Stdout is nonblocking, preallocated to the selected cap (at most one MiB), checked
before extension and drained in bounded quanta. Stderr is null; no helper read
threads exist. Stable slot/nonces prevent a retired reference affecting a later
occupant. Local reap/retirement releases no native capacity.

controlled_producer.rs embeds a small C **ControlledProducer**, compiled only in
the owned test root. Two private readiness latches prove overlap without a sleep-
duration assertion. ACK nonce/selector binds T claim, K preparation and full pilot
request, hence Caller/revision/profile/store/keys. Malformed, oversized, foreign
and missing ACKs remain unknown. The fixed admit-running scenario writes only to
a selected private native-state fd after matching the frozen request. Actual
ARC-0033 verification, K import and guarded T projection are still required;
stdout cannot promote facts. This is not production JSON authority/qualification.

LiveOwner::unit shares the real execution stop flag and monotonic cleanup cut.
poll_workers checks wall regression, wall/monotonic deadline and stop in a 250 ms
unit and signals owned children on failure. Signal/host adapters close that same
gate; no new user profile provider or global signal handler is installed here.

NativeCleanup::new/active closes execution first, retains/acquires the persistent
batch lock and creates a fresh finite cancellation-only Scope. Active cleanup
borrows the live lease; absent-owner cleanup never reconstructs one. Original
Handle/Owner are unchanged. Scope construction shares the initial publication's
three-second deadline instead of adding a renewed unit.

cleanup::run executes original reserve/admit lookups, current cancel preparation,
T claim, one owned invocation, actual receipt verification/import, ONE global
five-second wait, inspect/import/checkpoint suffix, concurrent joins and final
publication. Every nested read/guard/confirmation shares its absolute unit.
Claimed cancels skip prepare/claim/invoke and read only the original frozen key.
Actual already-proven terminal/no-execution slots skip native cancellation.

Workers are signaled immediately after gate closure, BEFORE publication.
run_with_reporting preempts an injected owned lane at the same boundary and polls
worker/lane joins against one two-second deadline. No report is awaited before
cancellation. Failed join or unproved/unpublished termination remains unknown.
cleanup::reconcile is a distinct exact-key/digest/selector read/import-only path:
no prepare, claim, send, cancel, spawn or recovered ownership.

## Remaining Integration

- Wire the native unit into the existing run_owned scope and its ongoing
  IPC/deadline/signal polling; the default foreground bootstrap remains inert.
- Run real K bind/declarations, verified pending composer reservation, two owned
  overlapping contributor CLI processes, prompt per-result imports/reporting,
  target-revision composition and the fresh full-candidate verifier.
- Require explicit trusted decisions at named consume/exclude/review/human gates;
  no worker verdict, automatic consumption, acceptance, exclusion or retry.
- Construct the real K/J capabilities inside the owned report lane, measure the
  material-report sequence against J's conservative capacity and expose refusal.
- Connect the actual report lane's owned stop/join adapter and exercise the full
  four-slot cleanup/reconciliation sequence in the connected four-role pipeline.
- Keep unsupported production/native-reader enrollment explicit. Controlled
  success is neither native qualification nor production Host registration.
- Repeat independent source review/two-thread QA, including complete pipeline
  stop/lost-ACK races, storage timing and actual J material-report capacity.

The architecture index is parent-owned and is intentionally unchanged here.

## Author Validation

2026-12-04, offline/locked installed dependencies, two Cargo jobs, two test threads,
system OpenSSL and the parent-assigned validation flock for every Cargo command:

| Focus | Final result |
| --- | --- |
| `team_controller::` | 19 passed |
| `coordination::native::tests::controller_support` | 2 passed |
| `handoff_reporting::native::` | 51 passed twice |
| `handoff_reporting::` excluding native | 32 passed |
| Strict library Clippy | Passed |

This is 155 executions of 104 distinct top-level tests. No full K or workspace
suite was run for this foundation. Independent review and final QA remain open.

Failure history is not erased by these passes. Initial T validation caught unsafe
numeric inventory sizing, repeated immutable-frame validation exceeding a control
unit, and a fault fixture targeting start confirmation instead of Owner publication.
Those were corrected without extending deadlines. Earlier two-thread J runs hit
the existing recovery/settlement five-second deadline; sequential passes were not
treated as closure. The J failure now reports reconcile/record timings, and three
subsequent two-thread runs passed with unchanged budgets, including the two final
runs above. The earlier timing variability is not conclusively attributed and
remains a final-QA risk rather than an acceptance or universal timing guarantee.

All validation output/fixtures used owned disk-backed cache roots. The final run
`c38.S6wRtyD7` verified command process groups had exited before removing the exact
root and checking absence. No provider, actual receiver, user-state or production
Host operation was performed.

### Identity And Current-Metadata Follow-Up

2026-12-04 author validation, still not an ARC-0038 completion candidate:

| Focus | Latest result |
| --- | --- |
| `coordination::native::tests::controller_support` | 5 passed, two threads |
| `coordination::native::tests::durable::imports::services::controller_` | 2 passed, two threads |
| Existing K four-role, linked-verifier rework and original-horizon regressions | 3 passed |
| `team_controller::` | 19 passed twice, two threads, 36.57 / 36.98 seconds |
| Strict library Clippy | Passed |

The new actual-service fixtures import real composer/contributor reservations
through NativeVerifier and the causal K journal before checking admission metadata.
They cover inclusive consent expiry, source expiry inside source callbacks,
revocation of the actual consent issuer inside a source callback, and historical
unknown cancellation preparation after execution/source horizons. They do not run
the four-role T pipeline or establish a native effect/cleanup call ledger.

Failure history remains open: the first follow-up T run had 15 passes and four
three-second deadline failures in 66.28 seconds (owned start, capacity refusal,
pending-checkpoint stop, and post-expiry stop). Test-only stage timing was added
without changing budgets or assertions. The next two-thread run passed all 19;
successful owned starts across two subsequent two-thread passes reported release
in 89-105 ms and capacity refusals reported 31 ms. This does not identify the cause
of the preceding timing failures
or justify an unconditional three-second/worst-case claim. Independent repeated
two-thread QA remains required; a sequential pass is not a substitute.

Every Cargo command used the existing parent-assigned validation flock, offline
locked installed dependencies, two jobs and system OpenSSL. Run roots
`c38-bridge.BUT5QInw`, `c38.NHNoo206` and `c38.lWF51g1G` were on verified disk-backed
Btrfs. A
subreaper supervisor stopped and reaped command descendants and verified process
group absence before exact-root removal/absence checks. No artifacts were retained.

### Bounded Native Unit

2026-12-04 author validation on Linux, base
`b1c8a396c7b7326e5c832652262e518fe3eee6a9` plus the uncommitted foundation.
No commit, new ticket, whole-ARC-0038 acceptance or native qualification is claimed.

| Focus | Final result |
| --- | --- |
| `team_controller::` including foundation, owned workers and executable cleanup | 24 passed, two threads, 16.99 s |
| `coordination::native::tests::controller_support` | 7 passed, two threads |
| `coordination::native::tests::durable::imports::services::controller_` | 5 passed, two threads |
| Strict library Clippy (`--lib -- -D warnings`) | Passed |

This is 36 top-level tests, not a full K/workspace/J rerun. The preceding pre-final
vector also passed these 36 tests and strict library Clippy; that is not a second
QA run of the final bytes. Tests exercise actual owned C
children, two readiness latches, bounded output/backpressure, malformed/lost/
foreign ACKs, actual verifier/import to T proof checkpoints, exact-key absence
without retry, current historical cancellation after execution/source expiry,
claimed-cancel non-reminting, actual authoritative completion versus late cancel,
stale K-projection publication refusal, callback-driven registry invalidation,
executable fake-clock ledger order and real stop/reap despite publication failure.

Failure history remains visible. An initial Clippy run was interrupted by its
outer command timeout; cleanup completed. A debug-info-enabled run had four
foundation three-second deadline failures and a timing-based overlap assertion
failure. Runtime deadlines/assertions were not extended. Overlap now uses two
actual readiness latches rather than comparing nominal sleeps; validation builds
use debug-info-free test binaries, still pinned/hashed exactly by the Host.
Successful reruns do not establish a universal filesystem timing guarantee.
The first positive native import also exposed the controlled source's missing
OwnedIo frame/budget witness when using SystemEvidenceIo alone. CoordinationPort
now preserves the existing owned publisher and witness under the same deadline.
A subsequent strict-Clippy manual-flatten warning was corrected.

`src/team_controller/validate.py` supervises only these focused commands using the
unchanged parent flock, offline/locked dependencies, two jobs, installed caches,
system OpenSSL and unique disk-backed Btrfs run roots. Its subreaper stops/reaps
owned command descendants and checks group absence before exact-root removal.
Final root `c38-abc.5fz975ws` and preceding root `c38-abc.psx2tgy8` were removed and
absence verified. No artifacts were retained, and no provider/receiver/user-state
or production Host operation was performed. Independent review and connected
four-role/report-lane QA remain the next phase on the same ticket.
No J timing rerun, full K suite, independent review or final acceptance is claimed
for this follow-up.

### Fresh Integration Correction

2026-12-04 fresh integration attempt, still **not** a normal-controller candidate.
The previously reported "unlocked source-I/O" blocker was incorrect. The accepted
K contract (lines 159-160 and 224-230) and F121 explicitly permit bounded local
selected-file/applicability SourceResolver reads under the existing
WorkspaceGuard. Native/runtime/proof-reader and receiver I/O must remain outside
the guard; journal publication itself also necessarily performs disk I/O.

- T `effect::native_facts` calls `controller_projection`; the latter retains its
  guard while `projection::project` selects and validates live sources.
- K `reporting_snapshot_with_guard`, used by J `report::derive_snapshot`, calls
  `projection::project_with_window` under the caller's retained guard.
- `projection.rs` calls the actual `SourceResolver::validate` for current rows.
  That calls `current`, which rereads the selected files twice. Semantic positive
  gates also validate live sources. These bounded local reads are the expected
  contract boundary, not a reason to move K/J source validation outside the guard.

New actual-component characterization
`controller_and_reporting_projection_allow_guarded_bounded_local_source_reads_and_detect_drift`
proves the isolated source callback can acquire the workspace lock before the
projection, but observes `workspace_lock_busy` during both the T projection and
the J K-snapshot path. The test changes an actual selected file in the latter
callback; actual SourceResolver validation detects the mismatch while the outer
guard remains held. All four diagnostic rows remain actual K data, no native
effect is prepared or claimed, and the K journal remains at four frames. This
test characterizes the allowed guarded local-read boundary and drift detection;
it does not test native/runtime/proof-reader or receiver I/O under the guard.

The proposed split-phase K/J production refactor and broader source-edit request
are withdrawn. No SourceResolver, K projection or J snapshot-flow change is
required by this probe. No journal/schema/rework change was made. The foreground
four-role pipeline and report lane remain unconnected; the incorrect blocker is
not justification for that incomplete integration.

Work is now paused for the user's semantic decision on an active-owner-only
private Plan transition for linked rework. The principal architect's proposed
representation uses the original Handle.plan_ref and a current/new immutable
approved Checkpoint.plan_ref while retaining the original live Owner, child,
gate, deadline and cumulative four-admission limit. This is a proposal, not an
approved transition contract or implementation authorization. No Plan transition,
new orchestration, second public run/Host or lost-owner recovery is being
implemented during the pause.

The in-scope prerequisite change adds `controller_service` and the controlled
owned-inventory wrapper over K's **existing** semantic mutator. Consume, exclude,
review and human decisions can now retain the same optional EffectBudget across
authorization, both guards, callbacks and publication/settlement. Legacy public
methods retain None behavior. T's private CoordinationPort accepts that sealed
semantic authorization without adding a wire grant or authority constructor.
A new preemption test closes the shared stop flag in the actual semantic
authorizer and verifies no journal entry or publication charge is created.

Prior validation before this documentation/test-name correction, all Cargo
commands using the unchanged parent lock,
offline/locked installed dependencies, two jobs, system OpenSSL and two test
threads:

| Focus | Result |
| --- | --- |
| `team_controller::` | 20 passed, 4 failed, 50.26 s |
| `coordination::native::tests::controller_support` | 9 passed, 0.41 s |
| `coordination::native::tests::durable::imports::services::controller_` | 5 passed, 7.21 s |
| Strict library Clippy (`--lib -- -D warnings`) | Passed |
| Scoped rustfmt | Passed |

The four T failures are actual owned start, capacity-refusal reason, pending-stage
stop setup and post-expiry stop setup. They report three-second deadline expiry;
successful start confirmation alone took 2.69-2.88 s before Owner publication
failed. No budgets or assertions were relaxed. This repeats a previously recorded
foundation timing failure and is not attributed conclusively to the machine or
this patch. A preceding validation attempt was interrupted by the outer 120 s
command timeout after compilation and before all T tests completed; it is not a
pass. No full K/J/component or successful normal four-role run is claimed.
The correction changes only this section and the probe's name, comments and
diagnostic label, preserving all assertions and actual behavior. Correction-only
validation is scoped rustfmt and whitespace checking; no Cargo build/test or
profiling run was performed, and no new test pass is claimed for the renamed test.

Validation roots `c38-abc.ywrdltzz` (interrupted), `c38-abc.3ekr1qoj` (T failures)
and `c38-abc.yr0txcg5` (K seams/Clippy) were on verified disk-backed Btrfs under
`/home/jdawson/.cache/agent-test-runs`. These exact roots were reported removed and
their absence checked. Successful final runs verified owned process-group absence
before removal. An earlier interrupted foundation run did not explicitly establish
compiler-grandchild reap; later final process checks found none remaining. Do not
extend those later checks into proof of every historical interruption's teardown.
No artifacts were retained. The validation supervisor now supports
the focused `seams` selection and preserves an earlier failing status while
continuing the remaining selected checks before cleanup. No providers, user
state, Djinn edits, commits, branches or worktrees were used.
