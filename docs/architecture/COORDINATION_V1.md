# Fixture-backed coordination v1

ARC-0019 adds a **separate, bounded local authority**, not native dispatch or an
issue tracker. Existing tasks, execution/preparation, archive and handoff formats
are unchanged. Preparations never become grants. There is no process launcher,
provider client, scheduler, packet resolver, session-run fallback or Markdown writer.

## Identity, trust and publication

`coordination::{apply, lookup, progress}` is the public service API.
`apply` takes a `TrustedLocalCaller` capability injected by the control plane.
`LocalOperator::new` represents an explicit cooperating operator invocation, **not
authentication**. Workers must not receive this capability, the operator CLI or
authority-store write access. An actor name or SHA256 does not protect against a
malicious same-UID caller. `worker_result` has a closed, separate payload and can
never record verification, acceptance, permission, native qualification or grants.

Initialization requires an **already existing task-ledger workspace/epoch**.
The operator explicitly supplies its exact `workspace_id` and `epoch_id`; every
subsequent read/write checks the selected ledger against that binding. No identity
is derived from a pathname; no tasks are imported or migrated automatically. This
increment deliberately supports ledger bindings only, not unqualified snapshots.
`authority_id` is an explicit opaque local ID scoped to that binding. Caller run,
assignment and attempt IDs must match the records exactly. IDs are not UI/PID or
legacy execution identifiers. Names in the shipped fixture are only fixture names.

The existing persistent workspace lock serializes control-plane publication.
`state/coordination-v1/000001.json`, etc. are immutable journal frames. Each frame
contains the complete local request, operator identity, immutable local decision,
revision and predecessor hash; an outer checksum uses the shared `coordination`
hash domain. A read validates the entire contiguous prefix, its checksums, schemas,
request bindings, transitions and decisions. It never repairs a gap or adopts a
temporary file. There is no authoritative mutable index/projection. Hashes detect
corruption, not hostile rewriting or deletion of an entire valid suffix.

A local request key is scoped to its coordination authority. Canonically identical
requests replay the same decision; changed bindings conflict. CAS is the complete
current journal revision, including keyed semantic rejections. A valid keyed
semantic rejection is frozen without changing assignment facts; malformed schemas,
unauthorized requests, stale CAS and same-key conflicts do not publish frames.
Publication atomically includes request binding and decision. Existing storage
primitives sync the temporary file, link the immutable name, then sync its parent.
Post-link sync failure returns `DurabilityUncertain`, never a fabricated rejection.
Only an explicit identical-key mutation confirms the retained prefix. Reads do not
confirm durability, initialize locks/directories, refresh activity or rerun work.
Successor writes confirm their retained prefix before publication.

Limits: JSON document/frame 1 MiB, nesting 16; at most 128 frames and 16 MiB total
journal bytes. There is no automatic rotation, reclamation or migration. Selected
sources, exact context, immutable receipts and seals follow the narrower common v1
limits. This local journal's transport ceiling can reject large otherwise valid
native transcripts; no truncation occurs. Private native artifact resolution and
native runtime consent resolution are **not implemented** here.

## CLOSED local mutation DTOs

These are **Coven-local**, not additions to `coven-djinn-pilot.v1`.
All fields below are required. Unknown fields/versions reject. `null` is allowed
only where stated. The outer envelope has exactly:

```json
{
  "contract": "coven.coordination.v1",
  "authority_id": "explicit-authority",
  "request_id": "unique-local-operation-key",
  "expected_revision": 0,
  "at_unix_ms": 1003,
  "operation": "initialize",
  "payload": {
    "workspace_id": "0123456789abcdef0123456789abcdef",
    "epoch_id": "fedcba9876543210fedcba9876543210"
  }
}
```

`at_unix_ms` is an explicit trusted-controller clock observation for deterministic
freshness gating, not a worker timestamp or authentication. `uint` is the v1 safe
unsigned integer profile; opaque IDs are 1..128 ASCII bytes (never filenames). `Ref`
means exactly `{id,sha256}` with a lowercase 64-hex digest. `Pair` below means the
two fields `request` and `receipt`, validated against **unchanged shared v1 DTOs**.

| Operation | Exact payload fields | Meaning / gate |
| --- | --- | --- |
| `initialize` | `workspace_id, epoch_id` | Both 32 lowercase hex; exact existing ledger required; revision 0 only. |
| `create_run` | `run_id, owner, epic_ref: Ref, planning_ref: Ref, composer_assignment_id, required_contributions: ID[], freshness_ms: uint` | Required IDs sorted/unique, composer excluded; freshness positive. Manifest is immutable. |
| `assign` | `run_id, assignment_id, purpose, owner, ticket_ref: Ref, ticket_revision: uint, scope_ref: Ref, context_ref: Ref, inputs_ref: Ref` | Purpose investigate/contribute/compose/verify. Dedicated composer ID must have compose purpose; required contributions must have contribute purpose. Starts assignment revision 1. |
| `revise` | `assignment_id, ticket_ref: Ref, ticket_revision: uint, scope_ref: Ref, context_ref: Ref, inputs_ref: Ref` | Increments assignment revision. Before admission, with no cancellation/unknown, selection can evolve without replacing composer reservation/capacity/caller. After admission, require reconciled terminal attempt and linked rework; old evidence retained, not current readiness/acceptance. |
| `begin_attempt` | `assignment_id, attempt_id, previous_attempt_id: ID or null` | Unique linked attempt; previous must be exact current ID or null for first attempt. Retry requires terminal local stop/no-execution evidence or the narrow definitive first-reservation rejection described below; unknown blocks. Contributor fan-out requires currently usable composer capacity. |
| `record_reservation` | `assignment_id, attempt_id, Pair` | Fixture reserve request/receipt only; no final context/provider/B. Records capacity/session/task refs, not execution. |
| `record_admission` | `assignment_id, attempt_id, Pair` | Fixture admit request/receipt only; exact reservation, assignment revision, context/input/scope hashes. Composer requires all nonexcluded inputs consumed/current/fresh. Freezes consumption/exclusion binding. |
| `record_cancel` | `assignment_id, attempt_id, Pair` | Fixture cancel request/receipt; original reservation/execution binding. ACK is not termination. |
| `record_result` | `assignment_id, attempt_id, seal, result_utf8, transcript_utf8` | Shared v1 seal, exact artifact byte lengths/hashes, caller/B/P/context/input/session/task/execution and reservation/admission refs. Immutable. UTF-8 fixture artifacts only; raw bytes retained in the journal, never opened as worker paths. |
| `record_observation` | `assignment_id, attempt_id, observation` | Shared v1 observation; exact retained receipt/seal refs and revision floor covering all retained related receipts, including rejections. Native revision and observed time cannot regress. Same-revision re-observation may refresh time only; newer revisions may add sealed result availability without rewriting terminal facts. Only causally valid reconciliation can clear unknown. |
| `mark_unknown` | `assignment_id, attempt_id, reason` | Nonempty reason; retain evidence/capacity and block blind retry. Cannot erase terminal facts. |
| `worker_result` | `assignment_id, attempt_id, result_ref: Ref, summary` | One immutable untrusted claim, summary at most 64 KiB; no candidate, decision or native authority. |
| `consume` | `run_id, assignment_id, assignment_revision: uint, result_ref: Ref` | Explicit exact current completed contribution selection. Retried siblings do not clear it. Changed revision/result invalidates the selection. |
| `exclude` | `run_id, assignment_id, reason` | Explicit required-input exclusion by the injected run owner only. Unchanged parent criteria remain unsatisfied. |
| `verify` | `assignment_id, assignment_revision: uint, result_ref: Ref, decision, evidence_ref: Ref` | Explicit operator check: pass/fail/deferred. Bound to candidate/revision; pass requires currently fresh own and selected-input evidence under run policy. Negative/deferred review can record a structurally bound result without renewing eligibility. |
| `human_decision` | Same fields as `verify` | accept/reject/deferred; accept binds the exact latest bound unexpired verification pass, cannot outlive that pass, and becomes inapplicable when it is superseded. Still a fixture review, never accepted native execution or ticket done. |

For `assign`/`revise`, `scope_ref.sha256` is shared structured policy P,
`context_ref.sha256` is the exact context byte digest, and `inputs_ref.sha256` is
the shared structured inputs digest. These are selected scope/context pins, not B.
Only the later recorded admit request freezes B/provider/consent. One frozen local
record per capsule operation per attempt is supported; changed request IDs/bindings
cannot replace it. Keyed native rejections remain fixture evidence and do not grant
anything. Native admission consent cannot be established by importing these bytes.

### Causal evidence, capacity and review horizons

New admission/cancel receipts must advance beyond every prior retained related
receipt revision. An imported observation must be at least the maximum retained
reserve/admit/cancel receipt revision, including keyed rejections, and carry the
exact accepted admission/cancellation bindings. Older evidence cannot clear unknown
or permit retry. This rule also protects eligibility when receipts arrive after an
earlier observation. No native request is issued by importing any of these records.

Both contributor fan-out and **pre-admission** structural composition require a
current-assignment composer attempt with a successful reservation and no admission,
cancellation, unknown, seal or terminal/no-execution disposition. A retained historic
reservation receipt is not usable capacity. A completed composer's candidate is
checked separately against its frozen consumption/exclusion binding and current
fresh contribution evidence; it does not require its old capacity to remain reserved.

Terminal observations may refresh their observation time at the same native revision
only with identical facts. A newer revision may converge from completed termination
to verified sealed result availability, or add an exact cancellation reference.
Caller/native identities, terminal cause and established termination cannot change;
established result/cancel refs cannot disappear or be replaced. Neither revision nor
time may move backwards, and terminal states cannot reopen execution. These are
fixture records, not a claim that the runtime was actually stopped by this module.
An imported seal and terminal observation must agree on cause, identities and
established termination in **both import orders**, even when the observation's
`result_ref` is null. A conflicting seal is rejected before occupying the immutable
seal slot; a conflicting terminal observation cannot occupy the observation slot.
Consistent earlier nonterminal observations and additive result publication remain
permitted. No assignment purpose can import successful admission after established
terminal no-execution. A legitimate late rejection may still be retained and then
reconciled with a floor-covering no-execution observation; rejection is not itself
termination or a grant, including after reserved cancellation.

Safe rejection retry is deliberately narrow: the attempt's first reserve decision
must be rejected with no reservation ref, no execution, no admission/cancel,
observation, seal or unknown. The frozen rejection remains available by its original
local key. An admit/cancel rejection, a known reservation or unknown execution is
not termination and cannot use this shortcut. No general no-reservation resolver or
automatic retry was added.

Each local review record has derived fields exactly:

```text
{contract:"coven.coordination.v1", authority_id, run_id, operation, operator,
 payload, at_unix_ms, valid_until_unix_ms, evidence_observed_at_unix_ms,
 supporting_verification_ref, decision_ref}
```

`decision_ref` is `{id:<original local request_id>,sha256:<structured coordination
hash of the whole derived record excluding decision_ref>}`. `supporting_verification_ref`
is an exact decision ref for human accept, null otherwise. These local refs do not
change shared capsule DTOs and are byte identities, not authentication. The
`evidence_observed_at_unix_ms` value is the oldest observation time supporting the
positive review, not the latest candidate refresh. Negative/deferred decisions have
null evidence time and validity end, and never grant positive eligibility.

Positive decision validity is capped at the original evidence horizon: own persisted
observation time plus run freshness, and for composers the minimum of all selected
nonexcluded contribution horizons. Human accept additionally caps its horizon and
evidence time to the exact supporting pass. Acceptance is applicable only while
that pass is the latest matching verification, still passes and remains current;
fail/defer supersession invalidates dependent acceptance. A later new pass cannot
silently rebind or resurrect it. A later refresh can restore candidate freshness
but cannot extend or resurrect an expired verification/acceptance. Fresh verification
and human acceptance must be recorded explicitly again. Future-dated observations
are not fresh. This does not turn operator clock values into authentication.

The local decision has exactly `contract, authority_id, request_id, request_sha256,
revision, outcome: recorded|rejected, reason: string|null`. `request_sha256` hashes
the complete local request in the `coordination` domain. The mutation report keeps
that immutable decision separate from current `delivery` status.

## Read DTOs and CLI

```sh
coven coordination apply --workspace /explicit/workspace --request operation.json \
  --operator owner --trust-local-operator
coven coordination lookup --workspace /explicit/workspace --request lookup.json
coven coordination progress --workspace /explicit/workspace --request progress.json
```

Files are bounded regular-file JSON inputs; commands discover no provider config,
credentials, sessions or transcripts. No command starts or stops native work.
`apply` requires both explicit operator flags. `lookup` input is exactly:

```json
{"contract":"coven.coordination.v1","authority_id":"explicit-authority","request_id":"original-key"}
```

`progress` input is exactly:

```json
{"contract":"coven.coordination.v1","authority_id":"explicit-authority","now_unix_ms":1003,"max_age_ms":100,"planning":[]}
```

Optional planning observations (the array itself is required) are closed
`{ticket_ref: Ref, status: nonempty string}` entries sorted/unique by ticket ID.
They are supplied observations, not Coven-owned ticket statuses. Exact ticket-ref
matching is required. The derived view separately exposes planning status, owner,
operational phase, scoped declaration, current/previous attempt, candidate,
freshness, persisted observation, local decisions, last verified evidence ref,
blocker and next gate. `running` means last persisted **fixture** state, not live
activity. Unknown/stale/deferred evidence is never done. Structural composition
eligibility is visibly separate from native qualification/dispatch, both always
false. Exclusions are visible scope reductions, not satisfaction of unchanged
parent criteria. Composer evidence/decisions become inapplicable if selected
contributions drift or become stale. Accepted sibling evidence survives retries.
The query's `max_age_ms` consistently tightens candidate eligibility, positive
review applicability and selected-contribution/composer readiness as well as labels.
It can never loosen run freshness or change the declared run mutation policy.
Positive reviews use their original evidence times under this narrower query, so a
fresh candidate refresh cannot make an old pass/accept appear fresh. Querying does
not expire/release native capacity, publish decisions or mutate any authority. Current
`decisions` and `last_verified_event` exclude inapplicable/expired reviews;
`historical_decisions` preserves them explicitly, including their original horizons.
`observation_causal` reports whether the retained observation covers the related
receipts now known locally. A later receipt can make an older observation
inapplicable; the derived phase then becomes unknown until explicit convergence.

CLI exit 0 means known local recorded/found/view outcome, 1 invalid/conflict/keyed
local rejection, 2 unknown/not-found/durability-unconfirmed. Fixed JSON diagnostics
never authorize rerun, admission or termination. Library callers retain typed
`Delivery` and errors instead of inferring authority from process exit.
Progress includes original capsule operation keys/digests as well as receipt refs
for later explicit reconciliation; it never issues lookup to a native adapter.
The serialized derived view is capped at 1 MiB and refuses oversize rather than
truncating evidence. Corrupt/unsupported persisted authority is an unknown outcome,
not a worker rejection or permission to recreate the store.
Selected task-ledger read failures cross a stored-authority error seam and produce
the same unknown/exit-2 result on apply, lookup and progress. Malformed incoming
requests are validated first and remain invalid/exit-1 even if the store is corrupt.
These pre-acceptance lifecycle corrections do not rewrite existing journal frames.
A history that violates corrected invariants refuses replay as unknown; there is
no automatic repair or migration of an unsafe first-candidate history.

## Frozen fixture and remaining gates

The byte-identical owned fixture is
`src/coordination/pilot-contract-v1-vectors.json`, copied from the orchestrator's
published epic inputs on 2026-11-30. Complete SHA256:
`e009ffd209bdeebe6111f47e16f0e18903d8a582c448fd3c93b54ee9cac80e7e`.
Contract publication SHA256:
`f2765388b5aa2e9c8a1d1eeb950152cd520a39e7b747c4ce0c838196c4d08d2c`.
There is no compile/runtime dependency on the notes checkout. Its semantic catalog
is a test requirement catalog, **not historical runtime evidence**. Native-only
tool enforcement, private artifact resolution, current consent/provider admission,
start intent/stop-join and actual cancellation races remain Djinn/ARC-0021 gates.

Focused tests validate shared codecs, exact fixture hashes/chain, closed schemas,
CAS/request binding, controlled concurrency, retained rejection/unknown/restart,
publication uncertainty, corrupt/missing/foreign authorities, non-mutating reads,
composition gates, scoped review and untrusted-result separation. They use explicit
operator fixtures and never real native/model providers. Native adapter conformance,
runtime qualification, context resolution (ARC-0020), independent review and any
approved source-pin transition remain separate. This document makes no acceptance
or runtime-qualified claim.
