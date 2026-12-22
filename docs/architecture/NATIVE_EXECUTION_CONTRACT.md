# Djinn Native Execution Evidence

`agent report-native` accepts closed `djinn.native-events.v2` captures and sends
`coven.native-events.v2` RPC reports. Existing v1 captures/RPCs remain accepted
unchanged. Both versions share reporter-wide sequence, observation identity,
capacity, gap invalidation and deletion fences in the volatile NativeStore.
The v2 frame bound is 196608 bytes, accommodating 128 bounded pending requests.
On supported platforms `doctor status` advertises native event reporting versions
`[1, 2]`; the integration-runtime capability remains `[1]`.

The capture has exactly `contract`, `instance_id`, `session_id`, `sequence`,
`event`, `activity`, `operation`, and `pending`. Event is `session.execution`;
activity is busy/retry/idle/unknown. Operation is null or exactly native execution
`instance_id`, `run_id`, positive JS-safe `order`, `state`, `reason`, and integer
`age_ms` in 0..30000. Accepted pairs are running/run_started,
succeeded/response_completed, failed/run_failed, failed/response_truncated,
cancelled/run_cancelled, and abandoned/run_abandoned.

Pending is a complete current read, at most 128 unique `(kind, request_id)`
entries, each exactly `kind` (permission/question), bounded `request_id`, and UUID
`occurrence_id`. Revalidating the same occurrence renews genuine wait evidence
without losing acknowledgement. A new occurrence resets acknowledgement. Read
failures must not be reported as an empty successful snapshot.

Execution instance/order/run fences survive evidence expiry and transport gaps
within bounded observation retention. Settled work cannot regress to running.
New ownership replaces old results. Retired execution instances cannot return;
the 128-entry retired-instance bound fails closed, rather than evicting a fence.
Null operations reconcile waits/activity but do not renew results or erase fences.
V1 idle likewise preserves result age; busy/retry conservatively clears results.
V2 null-operation busy/retry also suppresses an old retained result, but an explicit
terminal operation remains authoritative even if activity still reads busy/retry:
native settlement can precede its idle publication. Fresh idle reconciliation
after execution evidence expires recovers neutral idle without releasing fences.
Terminal evidence lasts at most `30000 - age_ms - 1900` milliseconds, and repeated
snapshots cannot renew its original deadline. Results are never persisted.

Fresh waits take precedence: questions mean input required, permissions mean
approval required, and mixed waits retain both reasons. Running is running;
explicit native success is success; failure and output-limit truncation are error.
Truncation reads `Response truncated: output limit reached`. Cancellation and
abandonment are neutral, not success. Expired/unavailable evidence is unknown.
No prompt, answer, raw error, request/run ID or terminal identity is presented.

The public observation/evidence fields of `coven.normal-observations.v1` remain
unchanged. Normal attached receivers can additionally include the separate,
optional [publisher health](AGENT_MANAGEMENT_CONTRACT.md#normal-publisher-health)
object; this is not execution evidence and requires a compatible pinned client.
Validated in-process publisher hints carry generic status/reason and monotonic
semantic deadlines separately from current hosting deadlines. Cached publisher
models cannot renew expired result colors merely because hosting remains current.
Kitsune enums and palettes are unchanged; native results do not prove assignment
acceptance or job completion, and producer claims are not caller authentication.

## Scope and Upgrade

Supported producers are ordinary local full-TUI roots with an owning Djinn
worker and native lifecycle/status/permission/question owners. Rust ask/session
run, mini, remote/external sessions, child projection and v2 execution are not
claimed. Native execution pause is unsupported: no synthetic pause, pause
controls or inference from terminal text, generic errors or waiting is provided.
No generic intervention signal beyond native questions/permissions is claimed.

New Coven accepts old Djinn v1. Old Coven rejects v2; both source versions need
upgrading for stronger semantics. No automatic installation or configuration
migration is performed. Restart loses volatile state; this does not add a receiver
epoch handshake. Replay protection is bounded by existing retention/restart.

## Compatibility Fixture

`tests/fixtures/native_execution/succeeded.json` is an inert complete producer
capture, used by closed validation, reducer and actual RPC-ingress unit tests.
Tests derive running/failure/truncation/cancellation/abandonment and pending
variants without contacting providers. Real producer output can be compared with
this shape and submitted to an isolated receiver using `agent report-native`.
Source tests do not establish installed or visibly rendered sidebar acceptance.
See [native attachments](NATIVE_ATTACHMENT_CONTRACT.md) for hosting qualification.

An optional source-pair integration test exercises the actual Djinn reporter,
Coven CLI/receiver, and generic presenter against an isolated fake Kit endpoint.
With existing Bun and the matching sibling source checkout selected, set
`BUN_BIN` to its absolute executable and `DJINN_NATIVE_REPORTER_DRIVER` to
`clients/djinn-ui/packages/opencode/test/coven/fixtures/coven-ingress-driver.ts`
in that checkout, then run:

```sh
cargo test --offline --locked --test agent_management_presentation \
  real_djinn_reporter_reaches_native_ingress_and_presentation -- --ignored
```

Use disk-backed scoped `TMPDIR`/`CARGO_TARGET_DIR` and cleanup as described in
[development checks](../operations/DEVELOPMENT_CHECKS.md). This harness feeds native
snapshot fixtures through real reporting components; it does not launch a model,
qualify native-owner emission end to end, or physically render the sidebar.
Its test-only reporter wrapper captures bounded CLI receipts inside the private
fixture directory to diagnose missing transitions; it is not installed reporting
configuration and does not retry delivery.
