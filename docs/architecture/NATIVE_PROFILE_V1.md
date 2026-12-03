# Native Profile And Evidence Capabilities

ARC-0033 supplies private profile/evidence capabilities, the Linux selected native
read adapter, and its parent-approved additive Djinn read-selection seam. Independent
code review and focused QA cleared the bounded source component, accepted by the
parent on 2026-12-03; this is not native qualification. There is no dependency on
ARC-0040. No operator profile,
operator-native execution or imported coordination state is provisioned here.

The implementation follows sections 2 and 4 of `native-coordination-api-v1`, the
pilot v1 DTOs, and the reviewed `djinn.worker-result-read.v1` contract. The Djinn
source basis inspected for result-read and native ownership/transcript semantics
is `73042ba54ebc44920fbd5350614855ffd94ca0de`, extended by the read-selection
checkpoint `c7d8f61fcde0dc7dae7e47fa022d46d2a24e630b`. Coven's reviewed source
checkpoint is `48d823eb3011100c1fe8ca68761aa6ded5206065`. Existing pilot/native-delivery
wire schemas, hashes and fixture evidence classes are unchanged.

## Trust Boundary

`NativeProfile` and `VerifiedNativeEvidence` have private construction, no
`Deserialize`, no generic data-to-capability conversion, and no fixture-receiver
promotion path. Public `ProfileData`, `FileIdentity`, `StoreBinding`, selector
data, retained records, and hashes are not capabilities. Reading their fields or
serializing them does not authorize a read, an effect, or a review decision.

Provisioning is crate-internal through `native_profile::trust`. The cooperative
trusted host must supply all of the following explicitly:

- Open selected Coven and Djinn executable handles, device/inode identities,
  exact source-inventory Refs and raw executable build Refs.
- Profile data pinning contract/vector, adapter and approved component-conformance
  Refs. Source refs must resolve immutable exact inventories; a commit label alone
  does not prove a source-to-binary relationship.
- An already-open selected store root, exact store/authority/workspace/epoch
  binding, and its root device/inode identity. `store_binding_ref.sha256` pins the
  raw SHA256 of canonical `StoreBinding` bytes; it introduces no structured domain.
- One exact Caller and bounded registry of original reserve, optional admit and
  cancellation requests, plus the host-selected source-manifest Ref. Admission
  selection requires a source-manifest Ref. Pending reservation may lack it.
- A trusted `ProfileHost` implementation resolving and approving the entire exact
  component selection. Approval is rechecked for every verification. Native
  component approval is a separate method whose default is refusal.
- A `SelectedRead` implementation with explicit controlled or operator-native
  provenance, current historical-read authorization and exact anchored store
  binding checks. Producer mode must equal profile mode. A controlled reader
  cannot become native merely by changing ProfileData.
- For `NativeRead`, a private existing controller-owned scratch directory and a
  current `HistoricalReadAuthority` implementation authorizing exact store,
  operation and selector reads, including revocation/expiry. There is no default
  authorizer and this is not execution consent.

These are trusted in-crate wiring seams, not public extension traits, JSON verbs,
actor-name factories, or an authorization framework. `NativeRead` is the concrete
reader; actual operator provisioning and component approval are later host gates,
not a permissive default implementation or an operator CLI installed here.
Absent native conformance cannot silently select a fixture backend. Host callbacks
must not infer ownership from a PID,
provider response, actor label, matching bytes or a schema-valid receipt.

Executable handles are checked as regular single-link files, bounded to 256 MiB
each, with exact raw hashes, counts, device/inode and before/after metadata at
provisioning and both ends of verification. The host transfers exclusive use of
these handles. Store root identity is checked and `SelectedRead::check_binding`
is called before and after every selected read. `NativeRead` also rechecks the
selected executable, and the native runtime checks actual authority binding on
each response as described below. Native profiles require a reader executable
binding matching the profile's exact device/inode/source/build selection; an
unbound reader is allowed only in controlled mode. Trusted source inventory/build/adapter conformance
resolution is the host's responsibility; this module does not discover source
trees, rebuild binaries, or substitute weaker source traversal for SourceCheck.

This is a cooperative local-controller boundary, not isolation from malicious
same-UID code or arbitrary in-crate trusted code. Component conformance and
controlled/native provenance are distinct from completed end-to-end qualification.
No capability in this module grants effect-specific current operator consent.

## Selected Native Reads

Djinn lookup/inspect/result/result-read now accept this optional all-or-none group:

```text
--expected-authority-id ID --expected-workspace-id ID --expected-epoch ID
--expected-store-device U64S --expected-store-inode U64S
```

IDs use existing bounded pilot conventions. Device/inode are canonical decimal
u64 strings, not safe-uint JSON numbers; leading zeros, signs and overflow reject.
Clap rejects partial groups before opening request/store data. The parsed
`ReadSelection` is typed DATA, not a capability or authorization grant.

Djinn's `load_verified_selected` checks the actual opened anchored root before
authority/artifact reads, then checks authority/workspace/epoch from the loaded
snapshot before artifact verification. The same verified `State` produces the
query/result-read output; there is no preflight followed by an unchecked reload.
Foreign/missing/corrupt selection returns an error without bodies or initializing
anything. All flags absent preserve ordinary query behavior. Result-read still
requires `--trust-local-controller`, still uses native ownership/transcript
verification, and retains its unchanged seven-field result-body response.

`native_profile::native_read::NativeRead` implements `SelectedRead` on Linux:

- Executes `/proc/self/fd/N` for its already-open pinned executable, never a mutable
  executable pathname, PATH search, shell, ordinary session or worker mutator.
- Passes only the four reviewed read operations, an explicit store path, a bounded
  controller-owned selector file, all five expected-binding flags, and result-read's
  explicit trust flag. Native no-follow traversal and the opened-root comparison
  bind the child to the selected store, including substitution/restoration races.
- Uses a no-follow opened private scratch directory with identity rechecks and a
  private temporary request file. Coven never parses private authority state or
  opens runtime artifacts/transcripts/control/provider/consent documents.
- Clears inherited environment, allowing only `LANG=C`, `LC_ALL=C` and an explicit
  `TMPDIR` pointing at the private selected scratch directory; stdin and stderr
  are null. Stdout is read nonblocking and bounded before allocation growth.
  Positive JSON must echo the exact selector and exit 0; only known absent states
  may accompany exit 2. Process exit alone never establishes a fact.
- Applies a three-second cooperative child deadline, kills/reaps the exact owned
  child on errors/timeouts, and removes its request file before releasing output.
  There is an unwind fallback for the owned child. Native read conformance excludes
  spawning detached work; the adapter does not claim descendant ownership from PID
  discovery or hard interruption of arbitrary uninterruptible kernel I/O.
- Resolves historical-read authorization before invocation and again after child
  stop/reap and request cleanup, even for an error response. Revocation withholds
  output. Local root/executable identities and hashes are also rechecked.

The former read-selection API blocker is addressed by the additive implementation,
not by weaker pathname preflights or a fake-backed operator-native constructor.
Actual source/build/component conformance and operator provisioning remain distinct
later gates, independent of ARC-0040. No production historical-read grant or
native conformance approval is enabled by these tests.

## Verification

`ProofSelector::decode` accepts only the closed tagged receipt/request,
observation/inspect-selector and result/result-selector sum. It reuses strict
native JSON parsing and pilot schema validators. Parsing produces untrusted
selectors, never proof. `NativeVerifier::verify(profile, selector, verified_at)`
requires an already-provisioned profile and an explicit safe-uint audit time.

Every verification looks up all selected original operation keys, including keyed
rejections. It compares full selected requests, exact Caller, operation and nonce,
operation-domain request digest and receipt Ref. Reservation R is never admission
B. The entire admitted request includes assignment revision, authorization Ref,
provider, context, inputs and policy, so changes under either old or new keys
cannot borrow a receipt. Reservation/session/task and admission/execution identities
must match authoritative observations and the whole original seal. Receipt
revisions, including rejections, impose floors on observations.
Successful admission must be strictly later than the successful reservation.
Acknowledged cancellation must be strictly later than reservation and, if it
names execution, later than the successful admission for that execution. These
causal checks do not arbitrarily order unrelated rejected operation requests.

Selected result metadata and, for observation selectors, an exact inspect read
are validated separately. Seals must agree with B, P, context/input digests,
reservation/admission Refs, native identities, terminal cause and observed local
termination. Even receipt/observation verification that relies on a seal runs the
result-read verification; it does not trust a codec-validated seal by itself.

The result reader assembles at most 1 MiB through exact opt-in result-read selectors
with original structured seal Ref, raw artifact Ref, exact Caller/reservation,
offset and 16384-byte chunk ceiling. Full response schemas, echoed selectors,
octets, progress, counts, EOF and complete flags are checked, then the full raw
digest is recomputed. Empty and non-UTF8 bodies are supported. The selected native
runtime must internally verify ownership envelopes and the transcript raw
digest/count/event range on each read, as the inspected Djinn result-read does.
This module never requests or receives transcript bodies or private control data;
only the selected raw result can leave `VerifiedNativeEvidence::result_bytes`.
It does not materialize artifacts; immutable controller-owned publication is a
separate integration responsibility.

Unavailable, missing, malformed, foreign, corrupt or denied reads return errors
and mint no evidence. There is no fallback to no-execution, retry, PID, idle,
process exit, mutable summary or worker claim. A verified rejection remains the
original rejection, not a denial of earlier execution. Cancellation ACK is not
termination. No read repairs, initializes, confirms or mutates native authority.

## Retention And Replay

Evidence records use the exact normative retained fields and capability-derived
origin/profile/store/source pins. Receipt lookup observations are audit-only.
Result evidence retains the entire immutable seal and a distinct raw artifact Ref.
The only structured domains added here are K/profile and K/proof-key.

Stable proof keys contain the common prescribed bindings and only the respective
receipt/request Ref, observation facts without observation time, or whole seal,
raw artifact Ref and terminal binding. Result keys exclude revision, observation
time and late cancellation refresh. Verification audit time never changes the key.
`reverify` performs the exact reads again before comparing keys. Returned fresh
audit data does not replace or rewrite the original evidence object. A facade
must retain its original import record/times and enforce its own keyed replay/CAS
contract; this component does not implement an import journal.

Per-profile in-memory retained floors reject receipt replacement, revision/time
regression, same-revision fact changes, native identity rebinding, lost admission
or result refs, and terminal changes. A terminal successor must retain the same
state or converge to `result_available`; it cannot move between `failed` and
`terminated` or regress from result availability. Previously observed local
termination is immutable even if the prior state was not terminal. Seals and
terminal observations are checked
in either retained order. Failed verification does not update these floors.
Failed stable-key comparison after a successful re-read may retain the newly
verified floors, but cannot change original evidence or an import record.
Floors are not durable coordination state: after restart the owning facade must
revalidate historical selections and compare its retained records/ProofKeys.

One mutex serializes verification and retained-floor updates for each selected
attempt. No workspace guard is acquired or held during native I/O. There are at
most 16 selected operation keys, requests/metadata responses are bounded to
256 KiB, result-read responses to 128 KiB, and assembly to 1 MiB. The assembly
budget is at most 64 chunk reads (one EOF read for an empty result). Short-progress
responses that exhaust that budget fail without evidence.
The concrete adapter bounds each child's execution/output, while other trusted
callbacks must bound their own work. This module does not claim to interrupt
arbitrary blocking kernel/storage operations.

## Controlled Coverage

The private test host and fake selected store/read transport use temporary owned
directories and inert executable bytes. They test all three proof kinds, stable
reverification, empty/non-UTF8/multi-chunk/maximum-size results, pending reservation,
frozen rejection, foreign binding/selector/Caller/request/native IDs, distinct R/B,
provider/revision/context/policy mismatches, unavailable authority, ownership and
transcript refusal, tampered bytes and chunk schemas, receipt/observation floors,
terminal immutability, component revocation, binary drift and no native promotion.

Additional controlled process tests compile an inert fake executable with the
installed system C compiler inside the owned disk-backed test directory. They
exercise the actual adapter's pinned descriptor after pathname replacement,
exact arguments and sanitized environment, pre/post revocation, foreign/missing/
replaced store, malformed/oversize/error/timeout output, request cleanup and exact
child reaping. One composes this process transport with the private profile and
full result verifier, retaining `controlled_producer` origin. Fake ownership and
transcript errors test propagation only, not native implementation conformance.

Djinn's own synthetic-store unit/CLI tests exercise real runtime read selection,
root/workspace/epoch mismatch, copied receipts under a foreign binding, canonical
flag validation, no-init/no-effect reads, valid selected sealed result retrieval,
and the existing native ownership/transcript tamper suite. Controlled HTTP server
fixtures in the existing CLI regressions are not real provider calls.

Terminal tests cover forbidden state regressions and unchanged floors on refusal,
independent local-stop immutability, same-state/additive convergence, and receipt
causality with all dependent Refs/request digests/seals recomputed. Compile-fail
doctests preserve the no-Deserialize/no-public-data-constructor boundaries.

These are controlled component/process and separate Djinn runtime tests, not real
Coven-to-Djinn executable interoperability, installed user-state access, actual
operator provisioning, source qualification, provider spend or end-to-end native
qualification. Subsequent integration, operator provisioning and qualification
candidates require their own fresh review and QA; the bounded source component's
independent review and focused QA are complete as recorded above.
