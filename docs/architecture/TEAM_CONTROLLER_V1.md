# Team Controller V1 Components

Status: the controlled normal native program now runs inside the original owned
Host child, using actual K services, T claims, owned workers and native cleanup.
The controlled owned J delivery lane is connected through the actual opaque J
port, selected Unix peer and native source verifier. The controlled candidate has
bounded source-review clearance, not runtime qualification or ARC-0038 acceptance.
The approved linked-selection path is connected to the original child's normal
program and actual dispatch gate through explicit bounded private operator IPC.
It stages T before K mutation and requires confirmed K linkage before T confirmation.
The latest expanded two-thread, opt0/debug2 qualification remains non-green:
435 passed and 11 failed across 446 selected unit entries, with three passing
compile-fail doctests. All twenty witness safety tests and the broader ordinary-K
regressions passed. Historical proof validation now retains two complete disk
observations but reuses the initial interpretation after exact final-byte equality;
live modes retain both loader replays. Connected rework completed with 399ms
remaining at its formerly failing verifier checkpoint. A later lifecycle-only
regression correction and diagnostic run passed five selected tests, including
connected rework with 374ms remaining; no subsequent full qualification occurred.
Several negative scenarios still did not reach their required fault witnesses.
These runs used the explicitly selected test-only append backend and baseline T log sync;
the default replacement backend and production synchronization remain unchanged.
Earlier ordinary Host starts exceeded the unchanged 3s limit; measured sync
callbacks accounted for about 2.94s each. The finite T-log sync comparison did not
establish a causal performance benefit for fdatasync, so it was not adopted.
The prior SOURCE 3.058s and J recovery 5.089s failures also remain unwaived.
Source clearance and successful controlled windows do not qualify timing reliability.
This is **not accepted ARC-0038 completion**, a production Host, native interoperability
qualification, provider permission, or human/project acceptance.
There is no operator command or public authority constructor.

The Contributions review gate still uses one absolute three-second unit for its
two explicit semantic Requests. Per-Request units are a pending scheduling
clarification, not implemented authority or a reset of any expired operation.
Any such change must retain bounded setup, sequential committed completion,
original Owner/batch limits, and refusal after uncertainty, stop or owner loss.
It would not resolve single-call storage stalls. Worker verification/import and
its T checkpoint remain one shared unit; no subdivision is authorized here.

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
inventory and confirmed start claim, and runs the actual `run_owned` program.
It does not reconstruct a capability from public wire data.

## Linked Plan Selection

The normal selection core borrows the original child's sealed active-owner context,
quiesces that child's actual gate, and requires an empty retired worker pool and zero
dispatch leases. The parent `OwnedHost` adapter is cfg(test)-only foundation support,
not authority to quiesce the child across processes. The core preserves Child,
Handle, Owner, generation, persistent
child-held lock, deadlines and cleanup allowance. `Handle.plan_ref` stays initial;
the confirmed `Checkpoint.plan_ref` advances to the explicitly approved selection.
Stateless embedded Handle equality is not weakened: transition records carry no
embedded Handle, Owner, claim or cleanup scope, and history checks their retained
refs against the actual confirmed Start and Owner records.

Fresh controlled enrollment may commit a bounded private lineage fingerprint in
the v3 catalog. Absence serializes exactly as before. Neither a running catalog
rewrite nor silent migration is supported. Restore requires the same independently
selected private lineage authority and K history source, not deserialization of a
grant from the catalog. The checksum is raw data integrity, not another T domain.

Actual K predecessor proof precedes a durably retained frozen T Stage. Only then
do the existing budgeted K bind and declaration mutators run, without a WS guard
held across them. Current K proof must match the frozen replacement revision
before explicit T confirmation. Generic apply/replay cannot confirm this pending
selection. Historical reads use actual K causal records under the existing guard,
without native/profile I/O or fresh execution readiness. Explicit exact recovery
returns data only, never an Owner or effect permit. Old fixed-Plan readers reject
these contextual histories; there is no backward-reader compatibility claim.

Sibling RoleStates, native refs and material-time horizons are preserved. The new
Caller starts pending with no copied native facts. Every retained Admit stage key
spends one of four cumulative admissions across Plans and Callers; replay adds
zero and no fifth stage is appended. An actual K rejected-Reserve no-execution
proof may settle only that old Caller's unused future hold, once. Actual retained
frames/bytes are never refunded, unknown holds are never released, and the four
cleanup-slot limit is not raised. Other unsettled predecessor holds refuse.

Foundation linked-selection tests use a real released/owned child and actual K Flow producer,
verifier, source and inventory services. Their T admission withdrawals are an
explicit conservative accounting model against confirmed K receipts, not four
orchestrated T workers or new effect permission. Already-terminal producer
withdrawals reserve no future native work; the rejected verifier Reserve retains
its conservative hold until proof-gated settlement. Production enrollment remains
default-deny. The normal controller integration described above is connected and
source-reviewed; complete green runtime QA remains outstanding.

## Causal Storage

`team_controller/journal.rs` publishes immutable stage/confirm pairs under an
existing WorkspaceGuard. Every frame is canonical, bounded and causally chained.
A stage alone does not establish a confirmed checkpoint or live permit.

The selected inventory lives outside the workspace. Its catalog binds workspace,
epoch, authority, root/directory identities, persistent batch-lock identity and
the independently selected Plan refs. Fresh controlled enrollment uses a private
version-3 catalog and an external, fixed `ownership.log`. The catalog includes the
log's device/inode identity, not its contents, so there is no hash cycle. The log
reduces to the entire tip, every selected frame inode/hash, unresolved publication
intent, remaining outcome allowance and protected stop headroom. Both old v1
(version-absent) and v2 snapshots are pure read-only inputs, never migrated.
Ownership is recorded before publication. Scanning matching filenames or bytes
cannot adopt a frame.
Deleting an entire stage/confirm pair is detected against the independent tip.
Parsed canonical frames may be cached only after complete validation; every load
still reselects and rereads the entire log inode, exact bytes including seals,
every selected frame inode/hash and the causal tip. Parsing may be reused only
for identical bytes. The cache is not an ownership witness or restart inventory.
The external witness is a trusted selected Host source, not protection against a
same-UID adversary rewriting both witness and T storage.

Pure lookup/status do not initialize, sync, confirm, repair, prune or reclaim.
Unresolved writes retain their holds even if no original-key frame can be found.
Only explicit exact pending-key confirmation may write with a CLEAN sealed log;
other keys, including historical mutations and stop, remain fenced. Confirmation
touches only the selected pair, never later unrelated entries. A missing anonymous
inode retains its frozen pending decision and charges; it cannot be recreated or
reclaimed, even by exact confirmation.

Original-key replay precedes CAS, clock and readiness checks and never recreates
a StartPermit. Changed request bytes conflict. All retained start decisions,
including pending stages, participate in run/batch/vector uniqueness across keys.
Linked stages also spend their Plan/batch/vector across keys. A pending selection
fences every other mutation. Failures close the original gate and clean up the
owned child independently; no rollback, refund, gate reopen or restart is granted.

Requests and frames are at most 1 MiB, final frames at most 256, metadata at most
16 MiB, and inert publication temps at most 16. Preflight includes the actual
encoded pair, actual catalog/log bytes and complete planned log growth, the
encoded remaining Owner outcome and at least 16 frames/2 MiB protected stop
allowance. Unknown holds are not reclaimed. Native claims also reserve encoded
worst-case outcome/cleanup pairs, including the duplicated checkpoint in each
internal request, maximum escaped Ref IDs and future operations/selections. This
is not a fixed 32 KiB or assumed one-MiB allowance. Per-caller durable holds
distinguish outcome transfers from actual usage and avoid reserving the same
cancel sequence again on admission. Precreation rollback requires NO log bytes
written and an unlinked anonymous fd. Any body write followed by failure fences
the live append cursor conservatively, even if an old complete prefix remains.

### Private Anonymous Publication

The parent-approved Option B candidate uses `team_controller/publication.rs`, not
a change to global storage or EvidenceIo. Linux O_TMPFILE/RDWR/CLOEXEC creates a
private regular zero-link inode on the selected device. Its live fd identity and
actual bytes are verified before an exact no-replace linkat through the owned
`/proc/self/fd` descriptor. No PID, matching hash, serialized source or arbitrary
path can reconstruct that ownership. Unsupported creation/procfs/link support
refuses before a native effect; there is no named-frame fallback.

One unresolved entry binds revision, phase, Request/Frame/previous refs, planned
target, nested canonical frozen frame bytes/length/hash, owned inode and anonymous
source. `journal.rs`'s private `inventory.rs` module accepts exactly four deltas:

- `Init { stop_bytes, stop_frames }`, sequence zero, exactly 2 MiB / 16 frames.
- `Begin { entry, charges }`, full frozen Stage intent and small absolute future,
  native (at most four callers) and stop counters, never a leaf-history snapshot.
- `Advance { completed_stage_ref, next }`, durable Stage and full owned Confirm.
- `Finish { completed_confirm_ref }`, durable Confirm and derived causal tip.

No arbitrary update, delete, rollback or prune exists. Derived leaves preserve all
history. At most 384 decision events plus Init represent 256 frames. Every closed
envelope binds sequence, exact previous-body SHA256, catalog hash, selected log
identity and delta. Strict canonical JSON is nested directly, not quoted/escaped
again. Unknown keys, malformed scalars, excess depth and noncanonical bytes reject.
The body is `TOWNBODY` (8 bytes), version 3 u32 BE, JSON length u32 BE, JSON and raw
SHA256 (32 bytes). A fixed `TOWNSEAL`, u64 BE sequence and raw body SHA256 follow.
Length is checked before allocation. Total framing/metadata overhead is bounded
by 4096 bytes per record, in addition to its actual nested frame bytes.

Enrollment exclusively creates the external log with NOFOLLOW/CLOEXEC, mode 0600,
regular type and one link. File and parent directory are synced before catalog
durability, outside Run. Appends open only the existing selected inode, verifying
owner/mode/type/link count, clean cursor/length/sequence, delta and peak budget.
Both selected-log read and append opens are NONBLOCK, so a substituted FIFO cannot
block before descriptor type/identity validation. Frame reads and exact confirmation
validate the actual selected descriptor's regular type, effective-UID ownership,
0600 mode and single link as well as its pathname identity and bytes. Anonymous
publication rechecks descriptor privacy after the prelink callback, before linking.
There is no replacement, truncation, creation or append-time parent-directory sync.
Append writes the FULL body, checks the original unit, syncs the log FILE once,
checks the unit, writes the fixed seal ONLY after successful sync, checks again,
then acknowledges the cursor. A visible body/checksum alone proves no sync.

Normal stage/confirm publication performs seven syncs per decision:

1. Create anonymous Stage; append/sync/seal Begin ownership and charges: 1.
2. Write/file-sync Stage; link owned fd and sync journal directory: 2.
3. Create anonymous Confirm; append/sync/seal Advance after Stage durability: 1.
4. Write/file-sync Confirm; link owned fd and sync journal directory: 2.
5. Append/sync/seal Finish; original-unit check before any fresh permit: 1.

Run plus Owner therefore has fourteen syncs, versus twenty in historical Option B.
The anonymous-frame publisher's behavior is unchanged. Run Finish is NOT merged
with Owner intent: readiness hash is unknown then. No absolute three-second unit,
grace period, clock or allowance is reset.

Readers recognize a linked unresolved inode only against the independent intent,
exact identity, planned target, bytes/hash and chain. It remains pending data, not
durability. If the anonymous inode was lost before linking, its frozen intent is
still readable pending data and fences successors. Only exact-key mutation may
resync an existing selected inode; recovery never issues a permit. Wrong inodes,
aliases (including outside-directory hardlinks), wrong targets, unexpected names,
catalog/lock changes and complete retained-pair truncation reject, never adopt.

Incomplete, torn, unsealed or invalid tails fence ALL mutations, including exact
confirmation. Reads return corrupt/uncertain errors, never an absent key, zero
usage or a permit inferred from a valid prefix. No resync search, auto-seal, repair,
truncate or prune exists. A failed live cursor stays poisoned even if its seal is
visible: that SAME Journal refuses load, present/absent lookup and status with
`team_controller_storage_uncertain`, not just mutations. A clean cold reopen may
explicitly confirm only the same existing planned
frame inode; it never recreates a missing anonymous descriptor or recovers permits.
Malformed/unknown new versions never fall back to the legacy reader. No public T
schema/hash-domain change, production enrollment or user-store migration exists.

Accounting includes actual Catalog + actual Log (including invalid tails) + actual
frame/anonymous data once per inode + native/future/stop data reservations + their
future log reservations + current-decision unconsumed data/log growth, all within
16 MiB. A pair A+B reserves A+B log bytes plus 3*4096 framing bytes, separately
from its data files. Future F bytes/N frames reserve F+ceil(N/2)*3*4096 log bytes;
protected 16-frame/2-MiB STOP data has its own log reserve. Consumed reservations
transfer into actual usage, not double-charge. Unknown/lost inodes retain charges.
At 100 frames/150 decision events, framing is at most 600 KiB (plus Init); actual
frame bodies occur once in the log and once in data files, not once per snapshot.
This retains useful bounded capacity, not a promise that every maximum request fits.

The fourteen-sync candidate is NOT universal three-second storage qualification.
Normal debug-info-2 Option B previously passed one QA process and failed one of
36 tests in a second (3.024 s boundary); its timing was NOT closed. Later green
runs cannot erase slow-window non-fit. Late publication withholds the native latch.
Independent review and QA remain required before timing closure.

### Private Log Sync Experiment

This unqualified experiment changes only the sync primitive for an ownership-log
append on its already-selected, checked inode. T-private `OwnershipLogIo` extends
`EvidenceIo`; its default `sync_ownership_log` calls that concrete adapter's
`sync_file`, preserving existing injected errors and delays. Explicit system I/O
selection can use `File::sync_data` for this one append boundary. Non-test builds
always retain the baseline `sync_file` / `sync_all` behavior and ignore the test
selector and phase-timing environment variables.

The same opt0/debug2 test binary can be launched in separate processes with
`COVEN_T_OWNERSHIP_LOG_SYNC=all` (also the absent-variable default) or
`COVEN_T_OWNERSHIP_LOG_SYNC=data` (candidate). Other values, including empty and
non-Unicode values, refuse T fixture setup with
`team_controller_log_sync_experiment`, before timed T work. The selector and
`COVEN_T_PHASE_TIMING=1` are captured once per process; do not mutate the environment
while tests run. Only the validated selection and enabled timing flag are forwarded
inside the existing controlled test-child command's `env_clear` block. Neither
variable supplies authority or changes worker execution environments.

No global storage implementation, public schema, frame file sync, enrollment,
initialization, namespace or replacement sync changes. Run plus Owner still has
all fourteen ordered barriers. Full body write/check precedes the selected log
sync; successful sync and the original deadline check precede its seal. Poisoning,
uncertain-write fencing, callback currentness, four cumulative admissions and the
original live child remain unchanged. There is no retry, grace period or deadline
renewal. Candidate-specific fault/delay tests use explicit private primitive values
and real system syncs without mutating process environment; legacy injected I/O
continues through its default hooks, including the deliberately delayed Host test.

When phase timing is enabled, test-only `K_IMPORT_PHASE` lines report fixed phase
names, elapsed microseconds and remaining milliseconds at existing bounded import
operation boundaries, including early returns. They contain no paths, identifiers,
payloads or secrets and add no reads, syncs or authority checks. Publication timings
include the selected controlled ownership-witness callback work; they do not claim
to isolate kernel I/O latency. There are at most ten lines per budgeted import.

Implementation and format checks are not runtime qualification. No same-binary
performance advantage, three-second fit, durability equivalence, or accepted
ARC-0038 performance claim is established by this experiment. Parent-scheduled
baseline/candidate QA and independent safety review remain required.

### Controlled K Witness Backend Experiment

The ownership-log `sync_data` ABBA comparison did not establish a causal benefit.
Production remains on the baseline primitive. The next experiment is confined to
the controlled K fixture's `DiskInventory`, implemented in
`coordination/native/tests/witness_backend.rs`. It is not production K storage,
a new T publisher, public wire authority, a migration or an accepted optimization.

Fresh test fixture setup resolves `COVEN_K_WITNESS_BACKEND` once per process:
absent or `replace` selects the existing `evidence.json` replacement backend;
`append` selects a fresh private `evidence.log`. Other values, including empty or
non-Unicode values, refuse setup with `controlled_witness_backend`. Separate
processes can compare both backends in the SAME normal opt0/debug2 test binary.
Never mutate the environment during concurrent tests. Only the validated selector
is forwarded in the existing cfg(test) controlled-child sanitized environment.
There is no production flag. Defaults remain `replace` until independently
qualified; this experiment does not change the T log-sync default.

Fresh private catalog metadata binds the backend version/mode, selected root and
witness directory identities and, for append, its log inode. Enrollment exclusively
creates a 0600, single-link regular log with NOFOLLOW/NONBLOCK/CLOEXEC, then syncs
the file and parent directory before catalog persistence and timed controller work.
Restore selects the recorded backend from the independently selected CURRENT
catalog, not the ambient selector or the existence of matching files. Unknown,
legacy or missing selection metadata refuses; there is no adoption or migration.
An append selection never falls back to `evidence.json` if its log is unavailable.

The append format stores FULL snapshots, not deltas. Every existing save call is
retained, including identical snapshots and the separate budget checkpoint. In
particular, it retains temp identity before writes, intended bytes/charge before
the actual write, actual owned link publication even on error-after-link, durable
false-to-true only after successful K file and directory syncs, and positively
observed cleanup. Runtime publications and catalogs still use the unchanged global
`write_owned` helper. The replace backend still uses that helper for evidence too.

Each canonical snapshot envelope binds version, sequence, previous-body SHA256,
stable catalog selection hash and selected log identity. The stable hash includes
the root/directory/log selection, workspace and authority; it deliberately excludes
the mutable batch/raw selections. Each full snapshot retains the existing complete
`catalog_sha256`, which the independent K inventory verifier checks against the
current catalog. No catalog field contains the log contents or tip: no hash cycle.
One envelope level is allowed over the baseline snapshot's 16-level nesting bound;
exact canonical-byte comparison rejects duplicates and noncanonical encodings.

Framing is `KWSBODY1`, version u32 BE, JSON length u32 BE, canonical JSON and raw
SHA256, followed by `KWSSEAL1`, sequence u64 BE and the same SHA256. Appends write
and verify the FULL body on the selected checked descriptor, perform one real
`sync_all`, recheck identity, then write and verify the acknowledgement seal. That
one body sync replaces the fixture evidence replacement's file-plus-directory
sync, not any K frame, namespace, raw-result or T barrier. A failed/partial body,
failed sync acknowledgement or incomplete seal poisons all cloned live readers
and mutators. Cold reopen rejects invalid/unsealed tails, without truncation,
resynchronization, repair or fabricated ownership. A complete sealed snapshot is
historical DATA only; it does not reconstruct native execution permission.

The envelope is at most the existing 1 MiB record limit, INCLUDING its private
metadata, so near-limit snapshots may refuse sooner than the replace backend.
Logs are capped at 64 MiB and 2048 events. The event bound accommodates the 256 K
frame ceiling's five usual witness saves per frame, separate pair budget saves,
raw-result witness saves and fixture setup checkpoints, with bounded headroom.
The byte bound is deliberately independent: worst-case maximum records may hit
it first. Neither bound promises universal baseline capacity or deadline fit.
One cache per independently constructed backend retains at most 64 MiB of raw log
plus its latest snapshot. Existing clones share that backend, but a restored
historical reader is NOT coupled to the live writer's Rc/cache. Every read/save
still opens, verifies and reads the ENTIRE bounded selected inode and checks its
private identity and length after reading. A fresh read can require another bounded
64 MiB buffer. Cold restoration starts without that cache.

The next private experiment reuses DECODE work for an exact fresh prefix. If fresh
bytes equal the complete cached raw log, decoding remains unnecessary. If they
start with that ENTIRE previously validated/acknowledged raw log ending at a full
seal, decoding seeds offset, total event count, previous-body hash and last snapshot
from that cache, then validates every tail record with the original framing,
version, size, depth, canonicality, sequence, hash, binding, identity and seal checks.
MAX_EVENTS applies to cached PLUS tail events; MAX_BYTES still applies to the
entire fresh file. Final descriptor/path identity and length checks precede any
candidate cache commit. Failed tails never publish a partially advanced cache or
return its old snapshot, and retain the original shared-live-poison behavior.

Changed or truncated prefixes use the EXISTING full parse from offset zero, not a
new rollback-rejection policy or a cached hash substitute. A consistently resealed
changed prefix may therefore parse as data, and a complete older sealed prefix
retains the historical-data nonclaim below. Cold readers validate every record.
This is not a production K loader change, current K authority/proof cache, shared
writer-reader cache, read skip, sync/barrier change, or new deadline allowance.

The targeted follow-up QA reproduced R with three verifier imports returned
Committed/Recorded, the last with about 1245 ms left, followed by an unattributed
checkpoint failure consuming the rest before native_facts diagnostics. Source
inspection identified an independently restored LinkedHistory reader whose
changed full raw log previously forced decoding EVERY full-snapshot envelope on
growth. That motivates this private decode-reuse trial and added initial-load/
nested-history timings; it does not establish a sole causal explanation, improved
fit, accepted performance or a green gate. Runtime validation of this new delta
remains parent-scheduled.

Checksums do not establish an externally remembered tip against a same-inode
rollback to an earlier COMPLETE sealed prefix. Independent current K history,
artifact and budget comparisons remain mandatory and fence inconsistent retained
prefixes. Rewriting both the independently selected catalog/witness and K history
is outside this controlled same-UID fixture trust model. No prefix scan may infer
missing ownership, and no cached or recovered snapshot is an authority token.

Explicit append tests exercise actual `OwnedIo` and independent cold restoration
after dropping the old engine/budget, native uncertainty/orphans/holds, witness
body/sync/seal failures, late sync failure, identity/alias/FIFO/mode/catalog attacks,
corruption, cuts, sequence/canonicality and record/event/total bounds. Witness faults
are injected in the witness I/O itself, not merely in `OwnedIo.inner`. The reporting
ownership-loss test removes the selected backend's evidence path in either mode.
All fixture artifacts remain under their normal managed temporary directories.

The targeted fault matrix enumerates all eleven bind checkpoints: Stage temp,
intent, link, durable and cleanup; Confirm temp, intent, link, durable and cleanup;
then the separate changed-budget checkpoint. Each injected position checks its
actual snapshot shape, not merely a callback count. Clone tests also inject an
error AFTER a complete acknowledgement seal: both old live handles stay poisoned
even though an independent cold reader can decode complete historical data. That
does not revive the poisoned live handles, recover an execution permit or establish
current K inventory proof,
and does not strengthen the complete-prefix guarantee described above.

A separate test successfully writes a Stage-link witness seal, then returns from
that successful callback after the actual controller's original three-second unit
expires. The original post-callback budget check must reject continuation. Positive
mandatory cleanup remains recorded, but no skipped directory-sync durability or
Confirm fact may be invented. Because bind is a metadata operation rather than a
T effect-permit issuer, this test checks the spent/pending original key and refusal
of a successor under the SAME expired unit, not a claim to have exercised T permit
issuance. Explicit fresh/restore constructor tests check both catalog-selected
modes against the unchanged process selector without mutating the environment;
cross-process selector observations remain parent-scheduled QA work.

With phase timing enabled, PID-attributed `K_IMPORT_PHASE` lines retain fixed labels.
One `K_WITNESS_COUNTS` line per controller mutation separately counts witness syncs
and underlying K file/directory sync calls. Witness callback time includes its
encoding, checking and I/O; underlying K sync time excludes witness bookkeeping.
Replace counts two syncs per successful replacement; append counts body-sync
attempts. These diagnostics add no reads, syncs or authority checks. No-op saves
are NOT skipped or bundled. Production K semantics/storage, public K/T schemas,
original 3s budgets, source currentness, four admissions and all fourteen T start
barriers are unchanged. Full source QA and independent review remain required;
there is no accepted performance, timing-reliability or durability-equivalence claim.

`K_WITNESS_LOAD` adds a diagnostic-only backend instance number, fixed reader
context (`evidence`/`save`), cold/unchanged/extension/fullfallback mode, total bytes,
reused prefix bytes, total validated events and decoded-record count, plus read,
prefix, decode/tail-validation and total durations and status. An early read or
identity/bounds error can report mode `unread`. Decoded records are not authority
or committed facts, and a failed candidate's counters do not commit its cache.
Output is capped at the first eight loads plus at most eight later extensions,
fallbacks or errors per backend, not one stderr line for every unchanged read.
`T_LINKED_HISTORY` separately records first-evidence and nested K-proof costs and
their remaining ORIGINAL unit budget, correlating the same diagnostic backend
number. It is capped at the first eight calls plus at most eight later error/slow
(at least 10 ms evidence/proof) calls per history source. Test-only checkpoint
initial-load start/end diagnostics include guard/load elapsed time and refusal
reason. These observations add no proofs or authority I/O and never split or renew
the original unit to obtain a passing result.

### Bounded Historical K Read Reuse

The next bounded A+B implementation changes only private K read mechanics, not
publication, durability, public wire data or Host enrollment. Historical
`linked_guarded` captures one call-local `ReadObservation` alongside the initial
validated History. It records every ordered Stage AND Confirm frame's exact bytes,
namespace presence/absence, frame names, classified raw directory names, and inert
temp names/lengths. It is neither a proof constructor nor a cross-guard/session
cache and is never retained in the returned proof. Bounds remain 256 frames of at
most LIMIT (256 KiB) each, at most 16 inert temps and the existing 276-entry
namespace bound. The observation retains at most 64 MiB of frame bytes plus
bounded metadata; the ordinary History has its existing separate memory cost.

After the SAME authorization, binding, lineage scan and independent inventory
callbacks, the original final binding check precedes a FULL fresh namespace
traversal and safe read of EVERY fresh frame. Loading and rereading share the
namespace classifier and managed regular-file reader; there is no weaker parallel
reader, new raw-source adoption, or T-style single-link requirement for K journal
frames. Known inert hardlink publication temps retain their original semantics.
Valid changed namespaces do not short-circuit frame reads. Structural unsafe/gap
refusals still use the shared original reader checks. Byte/valid-namespace changes
return StorageUncertain without decoding/adopting a new tail; malformed raw bytes
that can be safely read therefore classify as changed observations rather than
performing a second parse solely to distinguish their corruption reason.

Only exact observation equality permits reuse of the initial interpretation.
Final budget-inventory, epoch and original-unit checks remain. Current (live) and
Predecessor modes retain their original second full load/replay. The deterministic
interpretation audit found that stored-record validation/reduction uses retained
data and immutable selected `caller.batch` values, not Host/inventory/native-I/O
callbacks. Those callbacks are NOT suppressed: independent inventory and lineage
validation still run in their original phases. A test counter distinguishes one
store-loader decode/replay from two FULL disk observations; it does not pretend
the mandatory independent lineage scan or inventory validation disappeared.

`guarded_projection` now collects/sorts history entries once before the row loop,
still ascending by revision with latest-confirmed-import wins. Per-row and per-entry
budget checks, selection filters, and final sorted/deduplicated evidence output
remain. Broad hash/reducer rewrites are deferred. Focused tests cover actual
post-inventory early Stage/Confirm changes, apparently valid returned accounting,
namespace/raw/temp changes, valid append, truncation, malformed/gapped history,
pending/absence accounting, inert links, expiry on the last real reread, unchanged
live modes, and reverse-lexical import keys proving chronological latest wins.

With the existing timing flag, bounded fixed-label `K_LINKED_PHASE` diagnostics
report PID, mode, elapsed time and remaining original budget for authorization/
binding, first_load_replay, lineage, inventory, live_dependencies and final_reread
(or the unchanged live final_load_replay). A nested Historical `replay` timing
includes that initial loader's frame reads and interpretation; it overlaps the
outer first_load_replay timing and must not be summed with it. There is no new
authority I/O, synchronization or timeout renewal for these observations.

### Fresh Cleanup-Floor Negative Input

Fault 13 now selects a fresh TEST Plan with batch_ms=4000 BEFORE Plan hashing and
enrollment. Its original start/control units remain 3000 ms, and the test asserts
3s start < fresh 4s batch < the actual cleanup_bound() (121s). The original owned
active-child/batch-lock witness must be reached, then automatic cleanup must
return EXACT team_controller_cleanup_budget, joined=true, unknown=true and zero
ledger calls, reserves, admits, cancels and admissions. The retained checkpoint's
original start/deadline remain 10/4010; no live Owner is extended or renewed.

Inspection found no frozen one-second acceptance contract for this fixture;
the public schema accepts positive batch inputs under its unchanged ceiling.
This negative targets the cleanup reservation floor, NOT bootstrap expiry or a
one-second-startup fix. Historical 1.102s Run-confirmation and 1.134s IPC/startup
failures remain unwaived; the separate actual bootstrap/deadline-overrun tests
are unchanged. Production limits/defaults, four cumulative admissions, selected
source currentness, global storage/EvidenceIo, witness sync protocols and all
fourteen T barriers are unchanged. This is implementation, not qualification:
parent-scheduled source QA remains required and no universal 3s guarantee,
accepted performance or completed ARC-0038 result is claimed.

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

The default foreground child still waits for stop/deadline. A fixed cfg(test)
selection now chooses the actual normal native program through `run_owned_with`.
Only the authenticated bootstrap can construct `OwnedHostContext`; it transfers
the already-held batch File, original Handle/gate and original absolute deadline
into `LiveOwner`. No StartPermit is reconstructed or batch flock reacquired.
Generic checkpoint DTOs still cannot install native facts or claims. The normal
program invokes actual K consumption/review/human services under explicit typed
operator capabilities. T `completed` checkpoint promotion remains unavailable;
K acceptance and observed owned-resource cleanup are distinct outcomes.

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

## Normal Native Program

`run.rs` contains the bounded normal control loop (under 500 lines), with the
existing gateway/verifier/import calls in private `run_worker.rs`. `NormalInputs`
selects actual component inputs and typed semantic authorities, not an alternate
apply/import/verification backend. The actual K publisher retains its existing
owned-inventory witness and shared EffectBudget.

The program binds K and declares four slots, reserves and verifies/imports the
PENDING composer before either contributor reserve, then starts two contributor
admit children against distinct selected stores. Two readiness latches prove
overlap. The pool polls in at most 250-ms units; the first native result is
verified/imported while its sibling remains at readiness, not after a batch join.
Lost ACK uses the original native request lookup and K import, never a new key or
invocation. Reserve invocation/wait has an absolute three-second end; each
completed worker's entire native verification/import step shares one further
three-second unit, not a new allowance per nested read. Admit collection retains
its original at-most-75-second end. Neither wait renews
the original batch deadline or cumulative four-admission allowance.

Explicit private test commands at named input-review, independent-review and
human-decision gates invoke real ARC-0036 services. Their semantic authorities
bind the exact selected Request. Missing commands block rather than infer approval
from worker output. Composer finalization selects the target revision's consumed
vector, preserves the reservation/native IDs, and uses a newly resolved context.
The verifier reads the full materialized candidate and selected criteria in an
independent native store; its vector comes from the composer's revision, not the
verifier's target revision. Pass/accept are explicit scripted controlled commands,
not worker verdict policy or native qualification.

The fixture in `tests/native_run.rs`, compiled inside the existing K Flow test
module, restores actual capabilities from the independently persisted controlled
inventory in the original child. Its small selected C producer writes actual
native decision state after matching the frozen request. NativeVerifier reads and
K journal/import/materialization remain mandatory. There is no State.seed,
Evidence constructor, production JSON authority loader or stdout-harness parsing.
Execution profiles may select future requests; verified-read profiles enroll only
physically available receipts, because NativeVerifier validates every enrolled
request. Those bounded read profiles share the same original reader deadline and
stop flag and are selected outside WorkspaceGuard; guarded callbacks only return
the already selected capability. The verifier and its validation rules are unchanged.

Normal execution owns an IPC stop monitor. Gate closure signals workers and
preempts reporting before cleanup metadata/I/O. Monitor/report/worker joins share
the concurrent two-second ledger allowance. Actual NativeCleanup executes its
40-entry schedule, including one global five-second evidence wait. Selection and
scope publication share the initial three seconds via `active_at`; the driver is
still capped at cleanup-start plus 121 seconds. A current controlled cancellation
scope may include selection headroom; it does not extend that driver end.

The original Host's stop closes IPC immediately but retains its actual released
Child through the finite native schedule, capped by the original monotonic batch
deadline. Only then does it enter the separate two-second local reap allowance.
An inert child whose Owner/latch release failed retains the short two-second reap.
Neither a stop receipt, a cancel ACK nor a local child exit proves native termination.
Foreign cancellation scopes and historical Handles cannot extend the owned wait or
restore execution permission. Post-expiry explicit cancellation still requires a
fresh current cancellation-only scope, no longer than 240 seconds.

Normal execution signals owner, workers, reporter and monitor before constructing
cleanup inputs. All fallible cleanup setup results pass through the common owned
resource finalizer. Setup errors remain unknown; they do not skip the concurrent
two-second joins. A completed native schedule retains its original join deadline,
not another two-second join window. Cooperative callbacks must poll their enrolled
stop/deadline, including ordinary lock contention; kernel stalls are not qualified.

Admit binds the full selected T provider/model/credential tuple to the actual
frozen K request before T claim and at final invocation. Reserve and Cancel have
no provider payload and are not subject to this check. The qualified constructor
currently rejects tighter `control_call_ms` or `stop_wait_ms` with
`team_controller_limits_unenrolled` before effects; schema validity alone does not
qualify a 100 ms request for the 3 s/5 s schedule. Plan linking does not renew budgets.

The private guarded K projection supplies current selected native EvidenceRecord,
consumption, independent-review and human-decision refs to T. Worker claims remain
claims. All selected slots must be reconciled terminal/excluded and the actual
current candidate must have trusted review recorded for `Completed`; orchestration
completion is not universally a PASS verdict or project acceptance. This normal
workflow separately requests explicit human input. Successful resource cleanup
does not publish Stop or prepare unnecessary cancels. Historical `Completed`
survives Owner loss, while raw DTOs, exits, absent review and native errors cannot
establish it. Conservative future-work bounds include the newly projected fields.

Unused roles require confirmed K history with no effect preparation/native fact
AND no T reserve/admit operation, not a child-exit inference. Already authoritative
terminal/no-execution K proofs may settle unused T future-work holds under the
same validated guard. Retained frames/log bytes, unknown holds and cumulative
admission spending are never refunded. Fixed single-Plan outcome bounds use the
immutable selected Caller/keys and generated hash IDs; lineage-capable stores keep
the broad bound. No WAL format, synchronization barrier or storage ceiling changed.

## Actual Reporting Lane

The approved `ReportingCaller::provision_with_budget` extraction is implemented.
The legacy constructor delegates with None; Some checks the original CallBudget
before I/O, uses its guard, and checks after actual K derivation and identity
issuance. The original construction probe observed 3000 ms with stop closed and
zero host callbacks. Its replacement now requires `native_reporting_cancelled`,
zero callbacks and refusal within 250 ms; observed refusal was 0 ms.

A second, actual-component counterexample is
`reporting_lane_retained_caller_loses_current_inventory_after_worker_publication`.
A lane caller restored from actual durable K inventory initially has a valid
KReportingSnapshot. A real K publication through the existing owned publisher
makes that SAME caller's snapshot invalid; an independently restored caller has
a valid four-row snapshot. This is the currentness check J actually uses, not a
fake reporting counter or a wire grant.

The approved cfg(test), pub(super), consuming helpers in
`handoff_reporting/native/service.rs` now move the original opaque Journal and
SelectedChannel around a command-local, budget-validated ReportingCaller:

```rust
#[cfg(test)]
pub(super) fn into_controlled_store(self) -> (Journal, SelectedChannel) {
    (self.journal, self.channel)
}
#[cfg(test)]
pub(super) fn from_controlled_store(
    (journal, channel): (Journal, SelectedChannel),
    caller: ReportingCaller<'a>,
) -> Self {
    Self { journal, caller, channel }
}
```

No ownership, grant, permit or evidence is cloned, deserialized or reminted. An
actual old-permit regression proves that replacement caller identity rejects the
old DispatchPermit before any receive, while original-key claim replay returns
data without another permit. No production refresh policy is installed.

`ActualLane` in the controlled native fixture owns its thread, a 16-command opaque
channel and completion acknowledgements. Only paths, clock/owner labels, events,
absolute deadlines and the original irrevocable stop flag cross the channel.
Every material command reconstructs non-Send K capabilities INSIDE the lane from
the complete independently persisted current inventory. It derives all four rows,
checks the actual K material horizon through the command end, and constructs a
fresh ReportingCaller with Some of that same original budget. It never updates
an old caller's cached counters. The original owned J store/channel then move into
the actual service for prepare, one-shot claim/dispatch, post-ACK status, native
read reconciliation and the verified data-only Record continuation, before moving
back out. All operations retain the command's original stop/deadline.

`tests/reporting_lane.rs` is compiled in the assigned J transport-test scope. Its
actual SelectedChannel pins the private Unix peer's directory/socket identities
and credentials. The controlled receiver writes independently read native receipt,
message, two-event and status records; only J transport verification can issue the
opaque evidence. ACK comparison alone cannot establish Received. Scheduling stays
waiting-idle and turn/summary unobserved; there is no model turn or real user socket.
Sender/batch/vector/destination/consent and original owner remain bound across
fresh callers. Per-report read selectors bind the frozen original receive. The
fixture's clock is anchored to the original owned context, and material horizons
must cover the absolute operation end before any effect.

Composer reservation reporting completes before fan-out. Contributing reporting
is asynchronous so owned-pool polling continues. First-sibling material completion
is awaited with bounded pool polling while its sibling remains at readiness; the
sibling is released only after the actual J outcome, including a genuine refusal,
is visible. Completion waits do not hold WorkspaceGuard. Source/consent/IPC stop
closes the SAME execution/report budget flag, preempts all J waits and begins
native cleanup without waiting for reporting. The actual peer/store are dropped
inside the lane; lane/monitor/worker joins share the two-second cleanup allowance.
Queued unknown/cancelled events stay explicit and cannot initiate a new send.

The normal controlled material sequence delivered the first report with exactly
one N receive, then encountered actual `storage_limit` refusals. Measured after
prepare/claim/dispatch/native reconciliation: **8 frames, 72,439 retained bytes,
0 pending-hold bytes, 4 future frames / 7,294,052 reserved bytes**. Later refused
prepares left those numbers unchanged. Thus the original conservative reservation
for another ten-frame intent cannot fit the unchanged 16-MiB ceiling. No refusal
is fabricated, no event becomes Published on enqueue, and no 64-intent concurrent
fit is promised. Same-basis events retain the original attempt without retry;
new current verification/human refs remain material in the terminal attempt even
when that attempt is capacity-refused.

The explicit lost-ACK bridge test receives once, refreshes the caller, replays the
spent original claim without a permit, and performs only original-selector native
reads and local evidence recording. It proves exactly one reconciliation decision
(two frames), not a restored two-decision reconcile/Record path or a resend.

## Remaining Integration

- Independently review the connected normal pipeline and actual report lane,
  including capacity-refused material events and conservative partial-stop outcomes.
- Qualify the full four-unresolved-slot cleanup case and current adapter timing;
  fast controlled success is not a worst-case filesystem guarantee.
- Keep unsupported production/native-reader enrollment explicit. Controlled
  success is neither native qualification nor production Host registration.
- Repeat independent source review/two-thread QA, including complete pipeline
  stop/lost-ACK races, storage timing and actual J material-report capacity.
- Independently qualify the new private semantic/Completed projection and its
  owned-resource-only success path; project acceptance remains the K service outcome.

The architecture index is parent-owned and is intentionally unchanged here.

## Native Program Checkpoint

Historical checkpoint before the actual J lane connection. 2026-12-05 author validation, base
`021a627a539d8bf0fcd7759759705f31649cbf69` plus the existing WIP and this unit.
Every heavy Cargo parent used the assigned
`arc0038-resume-b04d9c32.lock`, offline/locked installed caches, two jobs,
normal debug information and system OpenSSL. No full K/workspace suite or full
J transport rerun was performed for this unit.

| Focus | Most recent result |
| --- | --- |
| Normal fixture module, final native bytes | 9 passed, 100.41 s, two threads |
| J opaque port and stopped budgeted constructor | 2 passed, 0.08 s |
| Strict library Clippy, final native bytes | Passed |
| T54, latest broader regression process | 51 passed, 3 failed, 139.01 s |
| Existing actual owned linked-feature cases, same broader process | 9 passed, 90.18 s |

The nine normal-module entries comprise seven owned-child scenarios, the actual
stale-caller counterexample, and a guarded bootstrap entry. The scenarios cover
four-role K acceptance, missing explicit review, source-generation and consent
revocation after a witnessed T claim with zero admit invocations, lost-ACK
original-key verification/import with exactly one invocation per role, actual
owned IPC stop with concurrent joins, and insufficient remaining admission budget.
Native cleanup runs the actual 40-entry schedule. Negative paths can retain
unknown receipts/cleanup despite confirmed owned joins; their passing prevention
assertions are NOT blanket termination or cleanup qualification.

Latest T failures are
`publication_callback_clock_regression_or_expiry_withholds_latch_after_owner_confirm`,
`replay_is_original_before_cas_time_and_restart_never_remints_start_permit`, and
`storage_tests::controlled_per_barrier_delay_crosses_original_host_deadline_without_owner_latch`.
The Owner case reached readiness at 1.864429 s and rejected at 3.050553 s before
the required Owner outcome. Earlier in this unit T54 passed all 54 in 87.28 s;
a later process had a different set of three timing/setup failures in 121.86 s.
These are real failures, not erased by later successful native scenarios.

The normal integration also exposed and corrected fixture inventory pollution,
zero-wait profile-construction contention, future-work capacity overreservation,
and premature read enrollment of unavailable future cancel receipts. A subsequent
attempt that combined reserve preparation, invocation and import in one unit
failed before verifier admission. The final program uses the existing distinct
bounded control-call stages: original preparation/claim/invoke validation,
absolute reserve CLI wait, and one shared verification/import unit. Nested reads
never receive independent renewed three-second waits.

Timing remains explicitly unqualified. Before the final guarded run, normal
integration had **4 passes / 5 failures in 92.53 s**: K initialization exhausted
its unchanged original control budget (`StorageUncertain`, remaining_ms=0), before
any admit. That process also exposed a weak negative assertion: zero invocations
alone did not prove the post-claim callback had been reached. Revocation tests now
require that witness. The final 9/9 fast-window pass is not performance closure,
and neither the older 3.058-second T failure nor the historical J 5.089-second
failure is waived. The reviewed J one-decision optimization was preserved, not
requalified by the constructor tests.

The full four-unresolved-slot cleanup reservation remains **121 s**; admission
still checks **75 + 121 + 9 = 205 s** against the unchanged **240 s** batch horizon.
Known terminal byte-hold settlement does not reduce that time floor or refund an
admission. The tests do not establish a universal worst-case filesystem bound or
four-unresolved-slot native cancellation success.

`tests/validate_normal.py` bounds each command log to two MiB and supervises its
owned process group as a subreaper. Unique TMPDIR/target/config/data/log roots were
on verified disk-backed Btrfs with over 300 GiB available. Every run, including
failed compilations/tests, reported descendant reap, process-group absence and
exact-root removal/absence. Final root `c38n.dek5hq33`, prior slow-window root
`c38n.iyzfr0t7` and broader regression root `c38n.tn4gwby0` were removed; no debug
artifacts were retained. No provider, user-state, installed Djinn, real receiver,
agent, commit, branch or worktree operation was performed. Actual J lane
integration, independent review and complete ARC-0038 acceptance remain open.

## Actual Lane Validation

2026-12-05 controlled integration follow-up. No new production Host, caller
refresh policy, native interoperability, operator registration or ARC-0038
acceptance is claimed. The old setup/deadline failures above remain history-open.

| Focus | Observed result |
| --- | --- |
| Actual J old-permit rejection and lost-ACK original read recovery | 2 passed, 2.74 s, two threads |
| Opaque J port / stopped budgeted constructor | 2 passed, 0.12 s |
| Full T54 after lane connection | 54 passed, 87.80 s |
| Full native J after lane connection, including new bridge cases | 59 passed, 31.47 s |
| Strict library Clippy | Passed |
| Focused owned four-role K acceptance plus actual J material delivery | 1 passed, 44.27 s |
| Latest nine-entry normal-module run | 5 passed, 4 failed, 96.70 s |

The focused successful run actually prepared, claimed, dispatched, checked
Received, reconciled selected native source evidence and replayed the original
claim without another send. It asserted current four-row sibling material while
the second child was held, actual J capacity refusal, and current verification
and human-decision refs in terminal material. The test's total includes hashing
the selected normal-debug test executable before the original start unit; it is
not an admission duration or a relaxed batch timer.

The broader run in `c38n.q35r605_` had **2 passes / 7 failures in 86.85 s** in the
normal module, before the passing T54/J59 commands. K initialization exhausted its
three-second budget before the intended scenario gates. A separate expired
pre-latch reader-enrollment bug was corrected: bind/declaration now enroll each
nested controlled reader once on that new call's ORIGINAL deadline/stop flag, not
on the fixture-construction window. This changes neither the call allowance nor
the batch clock. In the later nine-entry run, startup reached readiness but
withheld latch release at **3.061474 / 3.154855 s** in two cases; two more cases
failed K initialization with `StorageUncertain`, remaining_ms=0. Those four failed
tests are success, consent-revocation, owned IPC stop and lost worker ACK. They
were not skipped, serialized, retried inside the controller or converted to
passing prevention assertions.

Initial J integration also failed because the test receiver generated a non-UUID
native receipt ID. The real native codec rejected it; the controlled producer was
corrected without a schema change. The peer teardown now avoids a second panic
while already unwinding and joins the source writer before its source/catalog
directories are removed. Native source proof is still issued only by J transport,
not by this fixture or a parsed DTO.

Reporting shares the actual execution stop flag, including constructor, prepare,
claim, dispatch, settlement, original lookup and reconcile. The main child can
observe material completion without blocking the returned foreground parent.
Pool polling remains bounded while the sibling is held; stop interrupts material
completion waits before native cleanup. True storage refusals are recorded as
refusals, same-basis subsequent events retain the old attempt without retry, and
queued unknown events are explicitly cancelled rather than silently dropped.

The unchanged time ledger remains **121 s** and the full four-unresolved admission
floor **205 s** within **240 s**. No new effect or admission is authorized by
refresh, Received, a worker ACK, child exit, kill or local join. The single verified
J reconcile decision and data-only continuation remain intact. Positive fast
windows and the T54/J59 pass do not close the old 3.058/T setup, K-init three-second
or J 5.089-second risks. Parent source review and fresh QA are still required.

Every Cargo command used the same required external flock, offline/locked caches,
two jobs, normal debug information, system OpenSSL and unique disk-backed Btrfs
TMPDIR/target/config/data/log roots. The subreaper stopped/reaped owned compiler,
test and peer descendants before exact-root deletion and absence checks. Roots
`c38n.ner3mhcw` (schema failure), `c38n.m0dofadt`, `c38n.q35r605_`,
`c38n.0yuvwbi2` and `c38n.m8i83z5z` were removed; no debug artifacts were retained.
The final peer-before-directory-teardown check also passed both bridge cases and
strict library Clippy; its exact root `c38n.c9pyzwnk` was removed and absence checked.
There were no provider calls, user-state operations, installed Djinn execution,
real user sockets, commits, agents, branches or worktrees.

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

### Timing Investigation, 2026-12-05

Foundation pin: `021a627a539d8bf0fcd7759759705f31649cbf69`. This investigation
does **not** repair or close the timing failures. Only test timing diagnostics
were added; no deadline, executable proof, journal algorithm or rework behavior
was changed. The approved active-owner linked-Plan transition remains separate.

All six fresh T processes used `--test-threads=2`, unchanged three-second units,
offline/locked installed dependencies and two Cargo jobs. Each heavy command
used the unchanged parent lock `arc0038-resume-b04d9c32.lock`.

| Build / Diagnostic Vector | Results |
| --- | --- |
| Test debug info 0, executable 112,705,576 bytes | 24 passed three times: 17.27 / 17.00 / 17.31 s |
| Test debug info 2, executable 323,112,072 bytes | 22 passed, owned-start and capacity failed: 51.17 s |
| Test debug info 2, temporary callback probe, executable 323,243,600 bytes | 22 passed, pending-stop and post-expiry-stop setup failed twice: 51.91 / 52.02 s |
| Strict library Clippy | Passed |

This is 144 test executions: 138 passes and six failures, not six distinct failed
tests. All four historical failure cases were reproduced across the three failing
processes. Smaller-build passes are not closure; neither debug-info removal nor
test serialization is a repair.

The executable-hashing hypothesis was rejected for the timed start path. Hashing
already completes inside `TrustedRunSelection::controlled`, BEFORE `start_with`
constructs its ControlUnit. The child does not hash the executable again. Full
descriptor hashing took 2.05-2.09 s for the smaller binary and 6.31-6.50 s for the
larger binaries. The descriptor, identity checks and native execution guard were
not removed or replaced with a metadata-only cache.

Concrete counterexamples, elapsed from the ORIGINAL start unit:

- Owned start: start confirmed at 2.475558 s, spawned at 2.477331 s, ready at
  2.497437 s, then Owner publication failed at 3.676338 s.
- Capacity: successful iterations 97-101 took 1.506397 / 2.483679 / 2.243666 /
  2.793838 / 2.218277 s; iteration 102 returned deadline after 4.306969 s rather
  than reaching the storage-limit refusal. Successful smaller-build runs reached
  the actual storage limit at iteration 118 in 27.585-28.048 ms.
- Pending-stop setup: start confirmed at 2.164739 s, ready at 2.186314 s,
  publication failed at 3.653212 s. Eighteen publication callbacks consumed
  1.002548 s; total through owned cleanup was 3.663294 s.
- Post-expiry-stop setup: start confirmed at 2.989432 s, spawned at 2.990790 s,
  expired at 3.000013 s before ready. Twelve publication callbacks consumed
  0.754038 s; total through owned cleanup was 3.010096 s.

The temporary probe delegated publication operations to their original EvidenceIo
and logged only operation names, counts and elapsed durations, never private
bindings, input bytes or secrets. Individual file/directory sync callbacks took
0.10-0.40 s during failures. That probe was removed after measurement; the small
constructor/capacity diagnostics remain test-only and bounded by existing tests.

The synchronous storage schedule is the demonstrated non-fit, not a child hash
or slow readiness handshake. Each `Journal::append` saves the inventory three
times (hold, temp, final leaf); each `save` file-syncs and directory-syncs. The
frame publication adds another file and directory sync: eight synchronous calls
per frame, 16 per stage/confirm decision and 32 across start plus Owner. In the
post-expiry setup counterexample, 0.754 s was inside the four frame sync callbacks
and about 2.235 s remained in journal processing, including twelve inventory syncs.
The uninstrumented inventory sync attribution is not independently measured yet;
the observed callback delays and source call count do not establish the underlying
kernel/Btrfs cause. The tested storage schedule cannot currently be claimed to
fit the three-second start bound on this Btrfs profile.

At the end of that investigation the exact parent-owned seam request was
`src/team_controller/journal.rs`, only
`save`, `save_inventory` and their `append` call sites. First add test-only timings
for inventory encode/write, file sync, persist and directory sync, labelled
hold/temp/final with counts only. Keep all barriers and publication semantics.
This closes the remaining attribution gap before proposing any barrier batching;
no durability-preserving batching hunk has yet been proven. Do not simply delete
an inventory save: holds must survive callback failure, temps must be owned before
publication, and a confirmed decision must retain its independent durable witness.
If that exact schedule cannot fit, storage enrollment must remain unsupported,
not succeed on a restarted timer or extended unit. Journal edit ownership had not
yet been granted, so that investigation made no such edit. The subsequent
test-only instrumentation approval and measurements follow below.

Every run used system OpenSSL and isolated TMPDIR, Cargo target, config and data
directories under verified disk-backed Btrfs, with over 300 GiB available at start.
Subreaper supervisors stopped/reaped owned descendants and verified process-group
absence before removing exactly `arc0038-timing.7QjupLvt`,
`arc0038-timing.fG5IJuH5` and `arc0038-timing.zcRrlHid`; root absence was checked.
No artifacts or child processes were retained. The parent lock was not removed or
replaced. No K/J rebuild suites, provider/user-state operations, production Host,
native qualification or ARC-0038 completion is claimed.

### Approved Inventory Phase Probe, 2026-12-05

Parent approved ONLY test-only timing in `journal.rs`'s save/save_inventory/append
path, not barrier removal, batching or any journal algorithm change. The probe is
compiled only for tests and emits fixed cost/count fields when
`COVEN_T_PHASE_TIMING=1`. Thread-local scoped labels distinguish hold/temp/final
inventory saves, frame revisions and stage/confirm. Frame publication is measured
separately. No paths, hashes, request keys, bindings, frame payloads or secrets are
logged. All original operations, their order, return/error propagation and budget
check locations are retained; no clock is reset or new allowance introduced.

One fresh focused debug-info-2 process ran just owned-start and capacity together
with two test threads: **2 passed, 0 failed, 9.09 s**. It did NOT reproduce the
slow-sync window. The preceding debug-info-0 passes and three debug-info-2 failing
runs remain historical evidence, not timing closure. No full T/K/J suite was run
for this extension. Strict library Clippy and scoped rustfmt/whitespace passed.

Actual invocation after `cargo test --offline --locked -j2 --lib --no-run`:

```text
cargo test --offline --locked -j2 --lib -- --test-threads=2 --nocapture \
  team_controller::tests::actual_owned_child_returns_promptly_active_owner_confirmed_and_drop_reaps_without_adoption \
  team_controller::tests::clock_cas_overflow_and_storage_refusals_do_not_poison_original_facts_or_stop_headroom
```

All Cargo commands, including strict library Clippy, were prefixed with the
unchanged parent flock. Debug-info-2 executable size was 323,104,936 bytes; full
selected-descriptor hashing took 6.661240 s BEFORE the start unit. StartDecision
confirmed at 40.739 ms, spawn returned at 42.220 ms, ready arrived at 62.321 ms,
Owner confirmed at 97.276 ms, and the latch released at 97.305 ms.

The following are sums in milliseconds across each decision's two frames and six
inventory saves, not individual barrier maxima:

| Measured Phase | StartDecision | Owner |
| --- | ---: | ---: |
| Inventory encode | 0.386 | 0.566 |
| Inventory validation/temp creation | 0.136 | 0.128 |
| Inventory write | 0.040 | 0.039 |
| Inventory file sync | 9.590 | 6.873 |
| Inventory persist | 0.665 | 0.603 |
| Inventory directory sync | 8.669 | 7.547 |
| Frame write | 0.027 | 0.015 |
| Frame file sync | 4.224 | 2.149 |
| Frame link | 0.216 | 0.136 |
| Frame directory sync | 6.025 | 3.341 |
| Total instrumented work | 29.978 | 21.397 |

StartDecision's 40.739 ms includes 29.978 ms measured work and 10.761 ms outside
those phases. Ready-to-Owner confirmation took 34.955 ms, including 21.397 ms
measured work and 13.558 ms outside it. No expensive executable hash occurs in
either interval. Instrumentation output and other journal/host processing remain
outside these phase sums, so the sums are not a complete CPU or syscall profile.

The probe independently counted **eight file and eight directory barriers per
decision**: six inventory file/directory pairs plus two frame file/directory pairs.
StartDecision plus Owner therefore performed exactly 32 barriers. Their measured
barrier time was 48.418 ms of the 97.305 ms start path in this fast window.

Capacity's slowest successful iteration was 79: 220.308 ms wall time, 195.760 ms
instrumented work. Its two hold saves together spent 163.842 ms in file sync,
2.971 ms in directory sync, and 4.321 ms in other save phases; the hold-save total
was 171.134 ms. This is an aggregate of two saves, not a 163.842 ms individual
barrier claim. Iteration 102 took 118.915 ms; the actual storage-limit refusal at
iteration 118 took 31.113 ms. The 118 successful capacity decisions plus the
protected stop decision contributed 1,904 barriers and 4.397961 s of instrumented
work. Their summed barrier time was 3.031053 s. The separate initial capacity
StartDecision used another 16 barriers and 20.956 ms of instrumented work.

The freshly linked executable's mtime age was 0.319 s at the build/test boundary.
Read-only system-wide Dirty/Writeback snapshots were 3,556/0 KiB before compilation,
53,636/0 KiB after compilation and before tests, and 24,624/0 KiB after tests.
These are not target-specific dirty-byte or executable-fsync observations. No
linker fsync was observed or injected, and no global sync/cache flush, priority,
RLIMIT or process-state adjustment was made. This passing run despite fresh build
output does not establish or exclude a dirty-Cargo-target cause. The earlier
slow-window inventory distribution and underlying Btrfs cause remain unmeasured.

No durability-preserving batching hunk is proven by this probe, so none is
proposed or implemented. Parent review of the independent algorithm proposal
remains separate from this diagnostic permission.

Journal SHA256 after instrumentation:
`88a2b6fd462a1dc44d03ec27b2ffd37995e09a2d322c9556368342a045f2a140`.
Host/test diagnostic pins remain
`c691077e05ac41f0b34f8f8592470acacfb335a528a32a8e112e78e34b2b0870` /
`734adf4eb53634b62b455cc3007181719906d4c9dc8fa3e030d2486141f0d778`.

Unique roots `arc0038-phases.NdNIB1qX` and `arc0038-phase-check.zThbAJJK` were
created under the verified Btrfs cache parent with 303 GiB available. TMPDIR,
target, config, data and logs were isolated; offline installed caches and system
OpenSSL were used. Build/test logs were 6,965 / 218,175 bytes, each checked against
a two-MiB bound, and summarized without retaining raw logs. Subreapers stopped and
reaped owned child/compiler descendants, checked process-group absence, removed
only these exact roots and verified absence. No artifacts remain; the parent lock
was not replaced or removed. This is diagnostics, not ARC-0038 completion.

### Option B Candidate Validation, 2026-12-05

The parent approved implementation of the localized anonymous-inode Option B,
separately from the still-deferred linked-Plan transition and normal pipeline.
This is an implemented storage candidate, not just another timing probe, but it
does not establish universal timing fit, native qualification or ARC-0038 closure.

Final source validation, default debug-info-2, actual filesystem/owned child,
unchanged three-second budgets, two Cargo jobs and two test threads:

| Final Focus | Result |
| --- | --- |
| Full `team_controller::`, fresh process 1 | 36 passed, 39.17 s |
| Same full T vector, fresh process 2 | 36 passed, 39.17 s |
| Strict library Clippy | Passed |
| Scoped rustfmt and whitespace | Passed |

The final two processes disabled per-barrier diagnostic logging. They contain the
24 foundation/worker/cleanup entries (with the obsolete named-temp accumulation
test replaced by anonymous-intent loss fencing) plus twelve new storage tests:
72 final executions, no skips. The existing schema/hash/scalar, prompt active Child,
Owner-before-latch, stop-first, failed Owner cleanup, no recovered permits/PID
adoption, post-expiry stop, protected stop headroom and independent cleanup tests
remain exercised. The new tests cover exact ten-barrier order; ownership before
link; stage before confirm; every inventory/frame write/file-sync/directory-sync
cut; anonymous create/link/replace/cleanup cuts; old/new replacement outcomes;
pure pending reads; linked-stage/confirm exact recovery without permits; lost
anonymous inode fencing; wrong inode/source fd/target/alias/namespace; legacy
read-only/unknown versions; quota-field refusal; catalog/lock replacement; and
explicit unsupported linking without fallback. A deliberate 3.050 s post-readiness
pause also proves actual child cleanup and no Owner/latch after the ORIGINAL
monotonic start unit expires. This negative boundary is not a successful fast-I/O
timing proof. No synthetic per-barrier delay was used for the green normal runs.

The final 323,852,928-byte executable remained selected by full descriptor hash,
unchanged identity checks and native execution guard. Hashing took 6.45-6.51 s
outside the start unit. Actual prompt owned-start release took 75.569 / 75.010 ms;
pending-stop setup release took 72.429 / 73.340 ms; post-expiry setup release took
73.341 / 72.881 ms. Capacity refusal was iteration 118 in 31.050 / 31.064 ms.

Failure history remains explicit. Before final validation:

- The first attempted build exposed a test-hook TLS access error; no tests ran.
- The first compiled 31-entry Option B vector had 29 passes and two deadline
  failures (55.06 s), with start confirmation at 1.71-1.90 s. Checks were added
  between I/O phases so a late operation cannot begin another blocking phase.
- Two instrumented 35-entry processes each had 34 passes and one fixture failure
  (38.88 / 38.84 s). Its old first-directory-sync fault now hit ownership inventory,
  not the linked stage. The fault was retargeted to the second directory sync,
  preserving pending-checkpoint/independent-cleanup assertions. An unused test-only
  import also failed strict library Clippy and was corrected.
- The next NORMAL debug-info-2 35-entry repetitions were 35 passed (40.22 s), then
  33 passed/two deadline failures (58.07 s). Pending-stop setup confirmed start at
  1.963983 s, reached ready at 1.985564 s and aborted at 3.033755 s. Post-expiry
  setup confirmed start at 1.593035 s, ready at 1.614659 s and aborted at 3.051281 s.
  Owner did not confirm and no latch release was logged. This is a real non-fit of
  the reduced schedule in that slow window, not a debug-info/hash-time explanation.
  The final small change explicitly classifies unsupported owned-fd linking and
  adds its no-fallback test; it does NOT make that twenty-sync slow-window cost
  disappear. The two final green processes are fast-window evidence, not closure.

Instrumented predecessor runs independently counted ten syncs per StartDecision
and ten per Owner. In one fast owned start, StartDecision barrier time was
17.808 ms and Owner barrier time 12.105 ms, with release at 77.906 ms. Source
barrier reduction and safety tests are established controlled evidence; reliable
three-second fit on this Btrfs profile remains unqualified. Underlying kernel/Btrfs
and dirty-Cargo-target causation remain unproven; no global sync/cache flush,
priority/RLIMIT adjustment or deadline extension was used.

Every Cargo command used the exact unchanged parent flock, offline/locked installed
caches, two jobs and system OpenSSL with `/usr/lib` and `/usr/include`. No K/J suite,
provider, user-state or production Host operation was performed. This iteration
used eleven heavy Cargo invocations: eight test invocations (one compilation
failure, seven completed T processes) and three strict library Clippy invocations
(one import failure, two passes). Earlier pre-Option-B histories above are separate.

Each run had isolated TMPDIR, target, config, data and bounded logs under verified
Btrfs with 302-303 GiB free. Exact roots `arc0038-option-b.e9EqTtP5`,
`arc0038-option-b.vBVybXT3`, `arc0038-option-b.D2MeD5Ix`,
`arc0038-option-b.6KIAr7DL` and `arc0038-option-b.9jrmFGEK` were removed after
subreaper stop/reap of owned compiler/test descendants and process-group absence
checks; root absence was verified. Final logs were 24,378 / 17,625 / 6,814 bytes,
each below the two-MiB bound. No artifacts remain and the parent lock is untouched.

Final code SHA256 pins (documentation is checked separately):

```text
b800c6258d538f8a3daab81fc9d0abd62224913190c6d061058f3a2da8147187  src/team_controller.rs
0ad1c643a3f80f2ab2867de08a369cd4aaa79bb53246eb8bfc2b650306316aba  src/team_controller/host.rs
398a5a0c1f63230262cd1eb6c87b121eeeb31d94f26453e19b1bd4a53fb6c635  src/team_controller/journal.rs
e018e43d646ea294299677dceebe631e610e0d45f438ce53db7121f25d39f199  src/team_controller/publication.rs
97671f18580537e7193c14702c50fba2231f480b5cec63766ff416cce9b4dd20  src/team_controller/tests.rs
8b6e00fc343e8ce55c0cc693d68d6af6cf4491f16914582126a9645acb40fc2e  src/team_controller/tests/storage.rs
```

### Stable-Inode V3 Candidate Validation, 2026-12-05

The parent-approved B+C storage candidate is implemented, not design-only. The
private module is registered beneath `journal.rs`; production Host, public types,
schema, K/J, profiles, global storage and operator registration were not changed
by this iteration. Existing anonymous-fd creation/link behavior is unchanged.
Linked-Plan transition and four-role wiring remain subsequent work, not completed
ARC-0038. The canonical parent record remains `ses_db961100fffeXOp3LpqPVK2fiJ`.

Final pinned sources were exercised in a fixed sequence of THREE fresh normal
debug-info-2 processes, two test threads, two Cargo jobs, actual Btrfs and actual
owned Host children, with the original three-second units and no barrier logging:

| Process | Full T Result | Prompt Root To Owner | Prompt Root To Latch |
| --- | --- | --- | --- |
| 1 | 44 passed, 88.36 s | 80.575 ms | 80.597 ms |
| 2 | 44 passed, 89.12 s | 86.716 ms | 86.740 ms |
| 3 | 43 passed / 1 failed, 138.56 s | Not confirmed | Withheld |

Process 3 failed the positive actual-owned-child prompt-start test with
`team_controller_deadline`: Run confirmed at 2.673462 s, spawn at 2.674789 s,
readiness at 2.694887 s and release failure at 3.058207 s. This was ordinary I/O,
not a synthetic delay. No Owner confirmation or latch release was logged. The
post-expiry positive in that same process released at 2.573757 s. **Reliable
three-second timing remains NOT CLOSED.** The fixed sequence stopped there; it
was not retried until green. Earlier Option B QA's 36-pass process followed by
35-pass/one-failure at 3.024 s remains separate, unretracted evidence.

The strengthened existing clock-regression/expiry test passed in all final
processes. Its retained Boundary observer must see actual confirm revision 4;
independent lookup must return Committed with handle Some BEFORE the expected
invalid-clock release error, and the latch must remain absent. In slow process 3,
the two actual Owner confirmations were at 1.895917 s and 1.162371 s. An arbitrary
early setup/deadline error no longer satisfies that test. Separate late-readiness,
post-final-seal expiry and stop/preemption cases remain negative boundaries.

The final 336,443,376-byte executable was still selected by full descriptor hash,
identity and native execution guard. Hash preflight took about 6.75-6.92 s outside
the start unit. Controlled 250-ms delay at EACH real file/directory barrier crossed
the original Host deadline and withheld Owner/latch, failing release at
3.080293 / 3.080466 / 3.080081 s. These deliberate negatives are not the normal-I/O
performance evidence in the table. No deadline reset, grace period, skip,
sequential-only gate, RLIMIT change, cache flush or syncfs was used.

The actual ordered decision test asserts exactly seven barriers: log file, Stage
file/directory, log file, Confirm file/directory, log file. An earlier instrumented
v3 actual-owned-start execution independently counted fourteen barriers for Run
plus Owner. Enrollment barriers are outside Run. Strict library Clippy
(`--lib -- -D warnings`), scoped rustfmt and whitespace checks passed for the final
sources. Capacity refusal was iteration 118 in all final processes, followed by
successful protected Stop. At 100 frames the test checks actual log length against
frame bytes plus 151*4096 (150 decision events plus Init) and useful remaining
data/log stop capacity, rather than assuming every maximum request fits.

The final vector preserves the foundation/worker/cleanup negatives and retargets
the private storage tests to body/seal append boundaries. It covers every truncated
byte inside representative Init/Begin/Advance/Finish records (excluding valid
record boundaries); short header/body/checksum/partial seal; sync error and sync
success without seal; a visible seal after live failure; exact cold original-key
confirmation without permits; lost anonymous descriptors; whole-T-pair truncation
against the external tip; wrong inode/source fd/target/aliases/namespace; log inode
substitution/hardlink/mode; catalog/lock binding; bounded charges/native callers;
only four deltas; strict canonical JSON/duplicate/scalar/depth/length rejection;
and pure legacy v1/v2 reads with mutation refusal, including explicit null/unknown
catalog-version rejection. Real owned subprocesses are SIGKILLed mid-body and
mid-seal, waited/reaped, and cold reopen fences with no new effects. This proves
process-crash fencing, NOT power-loss durability.

Implementation failure history is retained:

- First build failed on encoding a Result instead of its Confirm frame; no tests ran.
- First compiled 41-test v3 process had 36 passes and five failures in 89.03 s.
  Four exposed stale binary-I/O/error/precreation/version test assumptions. The
  capacity walk also hit the original deadline at iteration 95, 3.136312 s. Exact
  byte-checked parsing reuse removed repeated log JSON decoding; it does NOT skip
  selected-inode checks, log reads, frame bytes or causal validation.
- A subsequent build caught a test cast/comparison parsing error; no tests ran.
- Initial strict Clippy rejected three integer APIs newer than the declared MSRV;
  they were replaced with compatible arithmetic, without changing MSRV/toolchains.
- The next 43-test fixed triple passed in 86.05 / 86.18 / 88.07 s. Final review then
  tightened explicit-null catalog dispatch and added the per-barrier negative.
  Those earlier green sources are NOT substituted for the final mixed results.

All twelve Cargo invocations used the exact preserved parent flock
`/home/jdawson/.cache/agent-test-runs/arc0038-resume-b04d9c32.lock`, offline/locked
installed caches, two jobs and system OpenSSL `/usr/lib` / `/usr/include` with
system pkg-config directories. No dependencies, toolchains, worktrees, commits,
agents, notes, provider/user state or full K/J suite were created or modified.

Six unique owned roots were created under the verified disk-backed Btrfs cache
parent (about 302 GiB free): `arc0038-v3.icwdlozs`, `arc0038-v3.w1cr2ww7`,
`arc0038-v3-final.d40vsyzp`, `arc0038-v3-final.300sa9l3`,
`arc0038-v3-final.yykfjzzg`, and `arc0038-v3-pinned.gf2oeqes`. TMPDIR, Cargo target,
config and data were scoped to each root; final command output was bounded below
two MiB (6,826 / 25,513 / 19,713 / 20,174 bytes). Subreapers and exit cleanup were
established before children. Owned descendants were stopped/reaped, tracked
process groups checked absent, then ONLY the exact owned roots removed and absence
verified, including failed runs. No owned test/build artifacts remain; pre-existing
cache entries and the parent lock were not removed.

Final code SHA256 pins, unchanged across the final triple:

```text
b800c6258d538f8a3daab81fc9d0abd62224913190c6d061058f3a2da8147187  src/team_controller.rs
0ad1c643a3f80f2ab2867de08a369cd4aaa79bb53246eb8bfc2b650306316aba  src/team_controller/host.rs
e15cd645c96bc5ff11e133a4d8df3e8d47563ce4d679ae72eaae6fbdaf15549b  src/team_controller/budget.rs
822e799f9c09c254c1d491779588efeb43240427f9f5e683992f083e19ef0869  src/team_controller/types.rs
6c6683197b719680201d50b11637ee63fc48628f148bae3962359531c9a272ac  src/team_controller/schema.rs
0c49745af7d36ae4ab5d03c883b6061b3d56692d332d4c8c5cfdb6ac1a06459d  src/team_controller/journal.rs
fc80f8a7cbc0c9ecfbc48d44fcc96226da5c75c6df89006c01b3d4fbae94329d  src/team_controller/publication.rs
f1285dde63ac5983cafaeffcc4728d6f6ed0b02a375fdc6169a57e6887ea3cda  src/team_controller/inventory.rs
1aade2a482fedc26395480539c2a573f9b1fa2176035ee8f9ffe5893dd8b6d43  src/team_controller/tests.rs
cc86dcbffb603d86d1b5c0e01cbe62e970a3f852e3e97fff11e4d2ce9426650b  src/team_controller/tests/storage.rs
```

The all-source aggregate is
`4cb3e4d42379fd3b5cbbaf847023005a8201391ba835363273d3853497cd2291`,
computed before and after the final triple by sorting all tracked/untracked
nonignored `src` paths, SHA256 hashing each file, then SHA256 hashing that manifest.
Documentation is checked separately and excluded from this source aggregate.

### Three P2 Storage Fixes, 2026-12-05

Independent source review `ses_db8e0e87bffe97vzKxFLK5kC3V` found three P2 defects
in the preceding candidate. The following fixes and regressions are implemented;
independent review clearance is not claimed. Parent-reported independent QA's
three fast 44-test passes and documentation/lint/format passes do NOT erase the
prior ordinary-I/O 3.058207-second deadline failure or older failure history.

- `Journal::load` now rejects the same poisoned live Journal before reading data.
  A failure after a FULL Finish seal no longer returns Committed for a present key
  or NotFound for an absent key. Lookup/read-lookup/status/read-status and mutations
  refuse with storage-uncertain. The regression reaches the third event's Cleanup
  hook, checks unchanged log/catalog bytes and charges, and separately verifies
  clean cold-reopen DATA, absent-key DATA and exact replay with NO StartPermit.
  The existing storage preemption assertion in `tests.rs` now checks the live
  error AND preserves its Committed cold-reopen assertion; no assertion was dropped.
- Both existing selected-log open modes, and exclusive enrollment, use NONBLOCK
  in addition to NOFOLLOW/CLOEXEC. Existing descriptor and pathname inode checks
  remain. The FIFO regression replaces the selected log pathname with a real FIFO
  without a peer, checks both open modes in an owned bounded subprocess, checks
  query/mutation refusal and unchanged retained original inode/bytes, and kills
  and reaps the probe if it does not return. The actual child passed in 0.01 s.
- One shared effective-UID/0600/regular-file predicate now protects log and frame
  descriptors. Pending and retained frame reads use the same selected descriptor
  for metadata, identity and bounded byte reads. Exact confirmation checks its
  actual returned sync descriptor, including after sync callbacks; publication
  checks privacy after the prelink callback and before the link syscall. Tests
  chmod real completed/planned Stage/planned Confirm inodes to 0640, 0604, 0660,
  0606 and 0666, preserving their identities and bytes, and require read/confirmation
  refusal without log writes or mode repair. A separate exact-open callback and
  both Stage/Confirm prelink callbacks change mode to 0666 and cannot promote or
  link the frame or issue a permit. A foreign UID is rejected by the predicate
  without privileged chown or changing the test user's identity.

No delta, seal, accounting, causal barrier or storage algorithm was extended.
Seven syncs per decision/fourteen for Run plus Owner, limits, public wire metadata,
production Host, K/J, profiles and global storage remain unchanged. Legacy reads
also require private frame descriptors; no snapshot or user-store migration exists.
Plan-transition implementation remains the next user-approved pending task, not
part of this fix or a claim of whole ARC-0038 completion.

One fixed validation sequence used the installed normal debug-info-2 profile,
actual Btrfs and owned subprocesses, offline/locked Cargo, two jobs, two test
threads and the unchanged three-second control unit:

| Validation | Result | Prompt Owner / Latch |
| --- | --- | --- |
| Strict library Clippy, `--lib -- -D warnings` | Passed | Not applicable |
| Focused `p2_storage_` entries | 6 passed, 1.30 s | Not applicable |
| Full T fresh process 1 | 50 passed, 88.67 s | 90.472 / 90.489 ms |
| Full T fresh process 2 | 50 passed, 88.36 s | 78.598 / 78.614 ms |
| Scoped rustfmt and whitespace | Passed | Not applicable |

The six new test entries include the FIFO subprocess entry, which is separately
executed by the parent FIFO regression. They increase the full T vector from 44
to 50 entries; the child execution is not added again to that count. No skips,
deadline extensions, retries-until-green or sequential-only runs were used. These
are fast-window results, NOT reliable timing closure. The unchanged per-barrier
delay negative withheld release at 3.081444 / 3.079835 s. Executable selection
still hashes the complete 337,104,616-byte descriptor outside the start unit.

All four Cargo commands ran under the preserved exact parent flock
`/home/jdawson/.cache/agent-test-runs/arc0038-resume-b04d9c32.lock`. System OpenSSL
used `/usr/lib` and `/usr/include`, with system pkg-config directories and installed
offline caches. No dependency/toolchain, K66 suite, production/provider/user-state,
agent, note, worktree, commit or global-tuning operation was performed.

The unique owned root `arc0038-p2.7ljx8q0q` was created under the verified Btrfs
cache parent with about 302 GiB free. TMPDIR, Cargo target, config, data and bounded
logs were isolated there. Log sizes were 6,826 / 7,002 / 20,584 / 20,582 bytes, each
below two MiB. Subreaper and exit/signal cleanup were established before child
creation. Owned compiler/test descendants were stopped/reaped, tracked process
groups verified absent, and ONLY the exact owned root removed and verified absent.
The parent lock and pre-existing `pn.HC9lGV` cache entry remain untouched. No owned
run artifacts remain.

Final changed-source SHA256 pins, identical before and after validation:

```text
1af2ce5039885ead999c28b4b4e5dc37f7d0bb6079bf499a3b89c6e98d713eaa  src/team_controller/journal.rs
a2914661db3cb739232f381d1586a901852caf8ac96ea5afbd4380bb3b123e0f  src/team_controller/inventory.rs
58f2912aa67baa7fd8ac12465e8f710d610d35483e96e40e018de7418e176a83  src/team_controller/publication.rs
a8aebd3152cb83e18185cc715c5ca2010e9ba51e2b0b21d86dcd738b2ac405df  src/team_controller/tests/storage.rs
24322258298aae267a313823c8ea90a2d87f354c160240feb43598165f441674  src/team_controller/tests.rs
```

The all-source aggregate, using the same sorted tracked/untracked nonignored `src`
manifest method as above, is
`b57b2d9017c73a18826d189c0a740f8714417e2ec57f9ecaf9d29c6a4c6d2265`.
Module registration, Host, budget, public types and schema retain their preceding
pins. Documentation is validated separately, not included in the source aggregate.

### COREARC38 Review Fix Candidate, 2026-12-05

Base `021a627`, existing Coven WIP; fixes 1/3/5/6/7 only. Connected REWORK
finding 2 remains deferred. No public wire/type, authorizer policy, NativeProfile,
codec, global storage, dependency, provider configuration or production enrollment
change. Existing default-false selection behavior is unchanged. No commits.

Author validation remains **unqualified**, not a green full-source QA result.
Every Cargo command used the external
`arc0038-resume-b04d9c32.lock`, offline/locked dependencies, two build jobs and
two test threads. The existing `tests/validate_normal.py` runner provided unique
disk-backed Btrfs-home roots, private tmp/target/config/data/log directories,
system OpenSSL/pkg-config, installed package/toolchain caches and subreaper cleanup.
No deadline increase, retry inside a control unit, serial-only gate, source clone,
live provider or actual user Root was used.

Observed progression, without replacing failures by later passes:

| Run root suffix | Result |
| --- | --- |
| `ozkit381` | Normal 7: 5 passed / 2 failed, 105.95 s; ledger expectation/bookkeeping corrections followed; strict lib Clippy passed. |
| `xaz28yl4` | Normal 9: 3 passed / 6 failed, 149.91 s, original native deadlines expired; T 54 passed / 1 new log-existence assertion failed, 87.39 s; J controller 2 passed; Clippy passed. |
| `bt4fjr6i` | Compile failed on missing T `Phase` qualification; corrected, no test-pass claim. |
| `q9zpec0b` | Normal 9: 1 passed / 8 failed, 139.78 s; native/start/import deadlines and setup failures; tighter-limit test, J controller tests and Clippy passed. |
| `pb0y__99` | Normal 9: 8 passed / 1 failed, 169.75 s. Actual success reached Completed with K-matching metadata and survived Owner loss; all three provider mismatch cases and all four cleanup-setup failure cases passed. Actual Host stop completed its ledger but the test required only `stopped`, excluding a valid raced-native-unknown error. A direct mismatch test incorrectly read an obsolete inventory file. |
| `6w14qruo` | Normal 9: 1 passed / 8 failed, 113.44 s; native deadlines again expired before target seams. The direct mismatch experiment also attempted independent inventories over the same T history and was correctly refused; removed rather than cloning/resetting Root or history. |
| `oo_p7oss` | Final focused actual K/T claim gateway: 1 passed, 4.31 s; cleanup ledger: 1 passed; tighter-limit enrollment: 1 passed, 0.05 s; J controller: 2 passed, 0.08 s; strict lib Clippy passed. This is not a replacement normal-9 green result. |

The normal mismatch test retains actual zero Admit invocation/claim checks and now
checks replay-derived cumulative admissions and absence of pending publication.
The normal stop test accepts `stopped` or native-unknown only after actual parent
stop, and still requires the complete ledger, joined resources, no acceptance and
no Completed outcome. No source/deadline failures were relabelled as successes.

Actual stop observation in `pb0y__99`: **13,311 ms** through `OwnedHost::stop`,
**12,895 ms** native cleanup ledger, `joined=true`, `unknown=true`. Stop mutation
publication failed in the race; that did not prevent IPC closure or original-child
cleanup. The 40 calls were StopAndScope; ReserveLookup, AdmitLookup, CancelPrepare,
CancelClaim, CancelInvoke, CancelImport for slots 0 through 3; one GlobalEvidenceWait;
Inspect, ObservationImport, Checkpoint for slots 0 through 3; ConcurrentOwnedJoin;
FinalPublication. Native unknowns remained visible. The global wait remained 5 s,
each control call at most 3 s, concurrent resource join at most 2 s, full native
driver bound 121 s, controlled cancellation scope 124 s including setup headroom,
and original execution horizon at most 240 s. This is not four-unresolved-slot or
kernel-stall qualification, nor proof from a cancel ACK or child exit.

The remaining seam blocker is repeatable but intermittent native publication/
inventory timing under the original 3 s units. In failing runs even startup
publication took approximately 1.2-1.4 s per stage/confirmation and native Bind or
receipt import exhausted the unit before the target scenario. Root cause is not
established as a filesystem or controller defect; the current controlled path is
therefore not qualified. Full source QA remains after phase-2 connected rework.

All seven owned run roots were removed after compiler/test/peer/reporter
descendants were stopped/reaped and tracked process groups verified absent.
Final cache listing contained only the pre-existing lock and `pn.HC9lGV` entry.
Bounded harness tool-output history is retained as history, not a build artifact.
Scoped rustfmt and tracked/new touched-file whitespace checks passed.

Final candidate source SHA256 pins (after the final focused validation):

```text
0e1aca5e34452a46b853ec2f2cb9c70363d8594c3b862d0206f7299aff011f83  src/team_controller/host.rs
ccbe6ee25512c70e2fbb007d7e8b17a92dd405313d7bf5e2a411a5f6d43789d2  src/team_controller/run.rs
169020fec2ece6561fa14b88a7ffb67f8e27ec7e099f7c201005bcacfa013201  src/team_controller/run_worker.rs
262b01505e6331683b28f1ec7e224f54247f02f70e4fffaa86894c288340ec56  src/team_controller/effect.rs
cbbc9fe0de1ae8a2bf0854b40ee62741e3766bdae4a69af2b4ba1df23f0c722f  src/team_controller/cleanup.rs
cc213eeb33906cdc2171f81434a8896c18b905e1b3d4efb6281fbaf4fadb0d85  src/team_controller/budget.rs
edb3c260f965667eb6e9a3e2cc163c3ad4603cbb3a5e5247e4c4ce49fbdcac02  src/team_controller/journal.rs
bab20d6e61fd874115abc139553c00a99150fea40f9025f050d8b832bec7c8db  src/coordination/native/controller.rs
b4ea84c3bfd8d6781aebbbd44df35014501dc5b96b5e12287b55d2da5fce7945  src/team_controller/tests.rs
0e1a537f7aa1c99ee9b1d7a110ca79a519ad72ae275f04d89b9b63e362b581d0  src/team_controller/tests/normal.rs
c7db41559835f0681e7d58e1d909bfedc2219a66fb433d4149db29eef8de3b35  src/team_controller/tests/native_run.rs
```
