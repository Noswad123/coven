# Planned checkout attempts

[Guides](index.md) · [Foreground jobs](FOREGROUND_JOBS.md) · [Job history](JOB_HISTORY.md)

## Overview

`coven attempt` explicitly plans Yggdrasil checkout creation, applies a saved
reviewed plan once, validates the new checkout, then dispatches the existing
implementation → automatic-review workflow. It is a separate lifecycle before
ordinary job execution, not a change to `coven job run`.

**Qualification:** the attempt commands are implemented and passed source-build
inert QA and independent source review. Separately, one byte-pinned Linux run used
source-built Coven with the selected real native Ygg for capabilities/create
preview, one fresh checkout creation, UUID lookup and physical Git validation,
followed by two serial inert workflow agents. Source dirty files, index, HEAD and
branch were preserved; read-only attempt inspection and duplicate-operation
refusal were also checked. The isolated user-data profile had no configured
attachments and uninitialized attachment consent: this qualifies that absence-only
route, not native configured-private-attachment behavior. Configured attachments
remain supported/approved by the policy below, with synthetic receipt coverage.

These attempt commands were not installed in the selected Coven payload; native-Ygg
source/build parity and broad installed compatibility are not claimed. Installation
is a separate approved action. No real provider, hooks/filters, global user
configuration, macOS or native removal/reconciliation/recovery lifecycle was
qualified. This observation is not an ongoing guarantee, a sandbox or proof of
task correctness or universal race/remote-quiescence safety.

Checkout creation is a real mutation. Approval includes **normal configured Ygg
attachments at apply time**, applicable Ygg consent and policy, and effects of
native hooks/filters. The frozen policy is `ygg_configured_at_apply`, not a frozen
per-file attachment list or a Coven attachment override/ban. Then-current attached
contents can be private; neither provisioning nor agents are a credential,
filesystem or security sandbox.
Plan digests and executable identity metadata check consistency, not authenticity
or a binding to specific private files.

## API / Interfaces

```text
coven attempt plan SOURCE --base FULL_COMMIT --branch NEW_BRANCH --path ABSENT_ABSOLUTE
    [--timeout-seconds SECONDS]
coven attempt run --plan-file FILE --apply-checkout
    (--prompt-file FILE | --prompt TEXT) [--from JOB_ID] [--agent djinn|opencode]
    [--timeout-seconds SECONDS] [--max-output-bytes BYTES] [--dry-run] [--json]
coven attempt show ATTEMPT_ID [--json]
coven attempt status ATTEMPT_ID [--json]
coven attempt cancel ATTEMPT_ID [--json]
coven attempt open ATTEMPT_ID
```

`plan` always emits the **complete JSON plan** to stdout; it has no `--json` flag.
Saving that output is an explicit user action. Planning performs bounded read-only
Git/Ygg inspection and Ygg's public create preview, but creates no attempt, job or
checkout and reserves no branch/path resources.

`run` requires the saved plan, **`--apply-checkout` even with `--dry-run`**, and
exactly one file or inline task. Dry run performs no attempt allocation, apply or
provider dispatch. Omit it only after approving real creation/attachment effects
and agent execution. There are no source/base/branch/path overrides, `--workflow`
or `--workers` on `attempt run`; the workflow is fixed. No automatic plan
regeneration substitutes new choices for the reviewed ones.

The agent defaults to Djinn on PATH with its ordinary native configuration;
OpenCode is an explicit alternative. Inline argv/history privacy and relative
prompt-file resolution from the invocation cwd are unchanged. Optional `--from`
copies untrusted saved-answer task data, not a session, permission or source
workspace; its full framed payload must fit the task budget.

`show`, `status` and `cancel` report readable text by default, with optional JSON.
`show` inspects retained attempt data/reports without provisioning or resuming work.
`status` separately probes the actual attempt owner. **`cancel` requests a stop**;
a receipt is not termination, remote cancellation or proof of checkout absence.
`open` invokes nvim on the **attempt retention directory**, not the new checkout,
with normal editor/environment effects. There is no attempt list command in this cut.

## Data Flow

1. **Plan exact intent.** Select an existing canonical Git source top-level, a full
   40- or 64-hex commit ID, a new branch and an absent absolute target whose parent
   already exists canonically. A dirty source is allowed, but only the explicit
   committed base supplies checkout history: uncommitted source changes are not
   implicitly copied as a change bundle. Configured attachments are a separate
   apply-time mechanism and can expose then-current contents.
2. **Save and inspect the full plan.** The `coven.attempt-plan.v1` envelope binds
   the operation UUID, source/base/branch/target, attachment policy, warnings,
   Ygg executable identity and full public create plan. Capabilities and identity
   are revalidated against the selected current Ygg binary. Changed/stale choices
   or incompatible capabilities are refused rather than silently replanned.
3. **Persist before apply.** An executing run exclusively allocates its attempt
   directory and durably saves plans, task inputs and initial record before apply.
   `apply.intent.json` with `may_have_started: true` is durable before the owned
   apply call. That marker is conservative intent, not proof that creation finished
   or even that a process started. An existing operation is not replayed.
4. **Apply once and validate.** Only a fresh, complete matching successful apply
   receipt permits checkout UUID lookup and physical checkout validation. Coven
   checks the returned checkout against the saved target/base/new branch, source
   common Git directory and existing clean-start/supported-repository constraints.
   Successful provisioning alone does not authorize model dispatch if validation
   fails. Checkout and attachment effects remain retained on failure.
5. **Run the existing workflow.** Coven launches one owned current-Coven CLI for
   the existing two-fresh-serial-leaf `implement-review` workflow in that checkout.
   It collects validated retained workflow records and a whole review report.
   The attempt's `workflow_job` is association metadata, **not** cross-workspace
   execution lineage. Normal job IDs and per-role reports stay in the job store.
6. **Retain the outcome.** Attempt status is initially `preparing`, then
   `completed`, `partial`, `cancelled` or `timed_out`. CLI 0 requires qualified
   provisioning, checkout and completed workflow evidence plus final persistence.
   A completed attempt means a generated review report, not accepted/correct work;
   `task_verification` remains `not_performed`. Failures retain available whole
   reports or explicit links, not silently shortened answers.

### Bounds and storage

| Bound | Limit |
| --- | --- |
| Plan/run timeout | Default 600 seconds; 1–3600 |
| Saved Coven plan / embedded Ygg plan | 128 KiB / 64 KiB |
| Each Ygg read / apply call | At most 10 seconds / 120 seconds, shortened by remaining time |
| Each Ygg stdout / stderr capture | 1 MiB / 64 KiB |
| Aggregate Ygg capture / calls | 8 MiB / at most 10 calls |
| Whole task, including optional saved-answer framing | 8 KiB |
| Whole report / complete change bundle / changed paths / generated prompt | 24 KiB / 24 KiB / 32 / 64 KiB |

Each command has one original deadline; an executing run shares it across
preparation, provisioning, checkout validation and the workflow, with no renewed
phase allowance. Stdin is closed for Ygg calls. Bounded cleanup and filesystem
persistence can finish later; there is no universal kernel-I/O time guarantee.
`--max-output-bytes` retains the existing per-leaf backend capture meaning, not a
provider-call/billing limit or bound on native-agent file writes. See the
[workflow guide](FOREGROUND_JOBS.md#implement-then-automatically-review) for all
unchanged capture, audit, drift, control and task-verification limits.

Attempts use persistent private data under
`${XDG_DATA_HOME:-$HOME/.local/share}/coven/attempts/attempt-OPERATION_UUID`, separate
from the sibling `jobs` store. The attempt UUID identifies Coven's operation; it is **not**
Ygg's recovery attempt ID or the resulting checkout UUID. Attempt/job stores must
remain outside the source/target and must not overlap protected Git/Ygg storage.
New directories are private and retained artifact files use mode 0600. Plans,
prompts, answers and receipts can contain sensitive data; these are not caches.

Key artifacts are `approved.plan.json`, `ygg.plan.json`, `prompt.txt`, `running.json`,
`result.json`, `apply.intent.json`, `checkout.validation.json`, `answer.txt`, and
bounded capabilities/apply/open/workflow stdout/stderr captures as phases occur.
`--from` also retains its new-task/source-answer snapshots. Incomplete phases may
leave only some artifacts. Store the returned attempt ID and evidence deliberately;
no automatic retention pruning or timed cleanup is provided.

## Edge Cases

- **Uncertain apply never authorizes continuation.** Interrupted, malformed,
  incomplete, partial or historical apply evidence leaves provisioning uncertain;
  no workflow is dispatched from it. An initial retained `preparing` record after
  interruption is not readiness, completion or resume authority.
- **No automatic recovery.** Do not replay apply, regenerate/recreate a checkout,
  reconcile state, break a fence, reset/delete user files or roll back attachments
  based on an attempt's failure/status. Preserve the operation UUID, target path
  and all evidence. Any manual Ygg inspection or lifecycle action needs a separate
  explicit decision; this guide does not supply an automatic recovery workaround.
- **Cancellation is local/cooperative.** The foreground owner uses bounded owned
  process cleanup and stops further dispatch. Status/receipt detail phases describe
  Coven's coordinator, not backend or remote liveness. Unconfirmed ownership,
  timeouts, lost receipts and finalization races do not prove that a checkout was
  never created or all server/remote work stopped. Repeating a request does not
  extend cleanup or grant apply-retry permission.
  Control assumes cooperating same-UID access, not protection from malicious
  same-user processes or permission derived from recorded PIDs/artifact paths.
- **Retain any checkout and evidence.** Workflow failure or findings trigger no
  automatic fixes, retries, commits, merge, push, checkout/branch deletion or
  cleanup. Ygg's normal configured attachments are approved behavior, not an
  enforced sandbox or a per-file list frozen by Coven. Read-only/no-delegation
  workflow instructions remain requests; direct role counts do not bound all
  provider calls or subagents.

## Example usage

These are **source-build instructions, not installed-command qualification** or
commands to run to validate documentation. Replace every placeholder deliberately: source, full
commit, new branch, absent target, saved plan location and an existing reviewed
task file. Choose a fresh output filename: shell `>` itself creates/truncates that
file, even though `plan` makes no product-state writes, and its permissions depend
on your shell environment. Review/protect saved plan contents.

```sh
coven attempt plan /absolute/source --base FULL_COMMIT --branch new-attempt-branch --path /absolute/absent-checkout > /absolute/checkout.plan.json
```

Inspect the complete saved JSON using your chosen viewer; do not `eval` it.
Confirm the committed base, target/new branch and normal apply-time Ygg attachment,
consent and hook/filter warnings. Then validate the saved plan plus task without
allocating an attempt or applying anything:

```sh
coven attempt run --plan-file /absolute/checkout.plan.json --apply-checkout --prompt-file /absolute/task.txt --dry-run
```

Only after explicitly approving real Git creation, configured private attachments,
hook/filter effects and provider costs, omit `--dry-run` from that command.
Do not supply a different workflow or worker count. Inline tasks are available
but expose their text in argv/shell history. After execution, replace `ATTEMPT_ID`
with the actual returned ID, not a guessed checkout or recovery ID:

```sh
coven attempt show ATTEMPT_ID
coven attempt status ATTEMPT_ID --json
```

To deliberately stop a selected active attempt, `coven attempt cancel ATTEMPT_ID`
is a mutating control request, not a validation probe. `coven attempt open ATTEMPT_ID`
starts nvim in retained evidence, not the checkout; do not launch it as a docs check.

## Related files

- [`src/main.rs`](../../src/main.rs) — explicit attempt CLI and acknowledgement.
- [`src/jobs/attempts.rs`](../../src/jobs/attempts.rs) — separate attempt API/ID namespace.
- [`attempts/coordinator.rs`](../../src/jobs/attempts/coordinator.rs) — plan, durable
  apply intent, checkout validation and owned workflow collection.
- [`attempts/transport.rs`](../../src/jobs/attempts/transport.rs) — bounded current
  public Ygg protocol, plan/receipt and executable-identity checks.
- [`attempts/store.rs`](../../src/jobs/attempts/store.rs) — private persistent data,
  one-operation allocation and attempt inspection/editor access.
- [`attempts/workflow_reader.rs`](../../src/jobs/attempts/workflow_reader.rs) —
  bounded managed-root consistency checks, not task acceptance.
- [Manual existing-checkout handoff](FOREGROUND_JOBS.md#use-a-yggdrasil-managed-checkout)
  — still available without new provisioning.
