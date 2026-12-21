# Foreground jobs

[Guides](index.md)

## Overview

Foreground jobs run your own prompt through native agents, rather than a canned
demo. The default is one agent; `--workers 2` opts into two parallel contributors
followed by synthesis. Djinn on PATH is the default;
OpenCode on PATH is an explicit alternative with `--agent opencode`.
The implementation is Linux-only and uses an existing project directory
(default `.`) as the agent workspace;
`coven init` is not required. Both agent paths are fixture-tested. A bounded live
smoke test also passed using installed Djinn with an explicitly configured
`gpt-6.1-sol` default; OpenCode remains fixture-tested only.

By default, `coven job run` launches **one foreground agent job** (`--workers 1`)
and retains its evidence. The optional managed workflow can launch up to three
direct agent jobs under one coordinator.
Add `--dry-run` for read-only preflight, without spawning a process or creating
job storage. Output is human-readable by default; add `--json` for machine metadata.

New jobs retain data centrally in
`${XDG_DATA_HOME:-$HOME/.local/share}/coven/jobs`, separately from the agent
workspace. Use [job history](JOB_HISTORY.md) for `list`, ID-based `show`/`open`,
storage selection and explicit migration of old project-local histories.

**Execution is not sandboxed.** The executable inherits the environment and may
read credentials, use the network, invoke paid providers, and modify the workspace
or other accessible files. Preflight does not prove provider readiness or protocol
compatibility. Do not use a real provider invocation merely to validate this guide.

This job is separate from the coordinated four-role engine; it does not establish
a four-role team or native execution authority.

### Verification limits

Focused unit, integration and CLI regression validation passed using inert agents
on a private PATH. The live Djinn smoke test produced and retained a manually
checked answer without changing the sample README. This validates one configured
account/model route, not general provider compatibility, sandboxing, or automatic
model-catalog discovery. It used Coven built from the checkout; it did not install
or activate a new Coven or Djinn binary.

Human presentation and progress passed focused inert-fixture tests; installed
public-command read-only `show` and dry-run checks also passed. No new live provider
job was run for this phase: progress validation used inert agents, separate from
the earlier live Djinn job, and does not establish general provider compatibility.

Parent-child association and `children` inspection passed focused inert-fixture
validation and installed public-command read-only query checks, including partial
results and legacy tracking-unavailable records left unchanged. No new live
provider was invoked: this qualifies recorded associations and inspection, not
nested-provider interoperability, authenticated delegation, liveness, full fan-out,
task verification or managed-team execution.

The `--workers 2` managed workflow was tested with inert backends; installed
human/JSON previews were verified without process launch or job storage.
Separately, one explicitly approved live managed research run through installed
public Coven succeeded using configured Djinn `gpt-6.1-sol`. Contributor overlap,
synthesis after both contributions, whole verbatim task/answer handoff and the
complete retained synthesis answer were checked. Only that account/model/workflow
route was exercised; research claims and estimates were not independently
acceptance-tested, and no Ygg/Lazygit integration was implemented. Three registered
direct child jobs do not establish provider-call counts, billing or absence of
unregistered delegation. This is not general production or sandbox qualification;
`task_verification` remains `not_performed`, and server/remote quiescence is unknown.

Central storage and history commands are installed and passed scoped validation,
including installed read-only queries/previews and one authorized same-filesystem
history migration with retained data and compatibility aliases verified. No new
agent/provider job was run for this storage phase. See
[job history qualification](JOB_HISTORY.md#overview) for the migration, legacy
lineage and editor-test limits; earlier live-route evidence remains separate.

## API / Interfaces

```text
coven job run [WORKSPACE] --prompt-file FILE [--agent djinn|opencode]
    [--workers 1|2] [--timeout-seconds SECONDS] [--max-output-bytes BYTES]
    [--dry-run] [--json]
coven job show ID_OR_PATH [--json]
coven job children ID_OR_PATH [--json]
```

All three commands default to readable text. Use optional `--json` for scripts:
`run` prints metadata without an answer string or progress, `show` prints only
the stored record, and `children` prints a bounded inspection snapshot. New run
records add `lineage` metadata within schema version 1; old records are not
rewritten or dynamically enriched by `show`. `run` requires a prompt file;
the optional workspace defaults to `.` and `--agent` defaults to `djinn`.
Coven searches PATH for the selected
agent and reports its resolved absolute executable and agent in preflight.
Missing Djinn fails with `job_agent_not_found_on_path`, never an automatic fallback
to OpenCode; unknown agent names are refused by the CLI. Arbitrary agents are not
supported. The CLI has no executable-path flag. Preflight neither reads agent
configuration nor probes backend versions; executable identity is metadata, not attestation.

`--workers` accepts only 1 or 2 and defaults to 1, preserving the single-agent
path. With 2, the selected `--agent` applies to every role; there is no separate
team command, arbitrary worker count or configurable workflow designer.

| Limit | Default / accepted values |
| --- | --- |
| `--timeout-seconds` | 600 seconds; integer 1–3600 |
| `--max-output-bytes` | 4194304 (4 MiB), shared across stdout and stderr; 1024–16777216 (16 MiB) |
| Prompt | Single-agent: at most 64 KiB; managed task: at most 8 KiB; UTF-8 and nonblank after trimming |
| Djinn JSON result | At most 256 KiB, one whole JSON value |
| OpenCode JSON protocol line | At most 256 KiB, newline-terminated |
| Extracted leaf answer | At most 1 MiB; managed eligibility/root answer has a separate 24 KiB bound |

The prompt must already exist and contain your instructions; Coven does not
generate `task.txt`. Relative `--prompt-file` paths are resolved from the directory
where you invoke Coven, **not** from the selected workspace. For example, if the
file is inside `./test-coven`, preview it with:

```sh
coven job run ./test-coven --prompt-file ./test-coven/task.txt --dry-run
```

The prompt must be a regular file; a final-component symlink is refused. Missing,
unreadable, nonregular, oversized, blank, and non-UTF-8 prompts are rejected before
the agent starts or job storage is created. CLI diagnostics show the requested
path and absolute lookup path without printing prompt contents. There is no
automatic workspace-relative fallback. The workspace is canonicalized and must
already be a directory.

`show` resolves a central ID or supported path, reads `result.json` (up to 1 MiB), checks schema version 1 and
`task_verification: "not_performed"`, and displays metadata plus a bounded answer
from `answer.txt` in the resolved physical directory. It performs no agent/PATH discovery,
writes, provider contact, launch, restore, retry, resume or live-process check.
Missing, invalid, oversized, symlink or FIFO answers do not prevent display of a
valid record or its exit 0; that exit means successful inspection, not job success.
`show --json` reads only the original record and never reads the answer file.
After migration, stored path strings remain unchanged; readable output uses the
current physical location. See [job history](JOB_HISTORY.md#list-and-inspect) for
legacy path compatibility and central ID browsing.

### Managed workflow: two contributors, then synthesis

`--workers 2` creates a local Coven coordinator and starts `contributor_a` and
`contributor_b` in parallel. The first requests practical minimal-change analysis;
the second requests independent alternatives, risks and architecture analysis.
Only after both qualify does a third role, `synthesis`, combine their complete
answers with the original task. This is **up to three direct managed agent jobs**,
not a bound on provider/model HTTP calls or all backend subagents.

Every role requests read-only analysis, no Git writes and no delegation. Those
are prompt instructions, not enforced permissions: tools remain unchanged, the
workspace is shared, and this is not a sandbox or worktree isolation. Coven does
not automatically commit, perform Git writes or merge changes. There is no
background workflow, resume, automatic retry or general team-completion engine.

The coordinator launches the current Coven executable, not another Coven from
PATH, for each owned single-agent role. Child Coven CLIs retain the original
invocation directory so relative/empty PATH entries keep their meaning; actual
agents run in the selected workspace and are still selected on PATH. The root
records the real coordinator executable/cwd separately from `backend_preflight`;
it does not invent a root backend model, session or agent-process result.

#### Managed budgets and synthesis gate

| Managed bound | Limit |
| --- | --- |
| Original task | 8 KiB |
| Eligible contribution / synthesis answer / root answer | 24 KiB each |
| Generated role prompt | 64 KiB |
| Captured stdout from each owned Coven CLI | 1 MiB |
| Captured stderr from each owned Coven CLI | 64 KiB |

`--max-output-bytes` still bounds combined backend stdout/stderr **per leaf**, not
the whole workflow or native-agent file writes. Synthesis receives the full task
and both full answers verbatim, delimited by UTF-8 byte lengths. No answer is
silently truncated or replaced with an extra-model summary to make it fit.
An answer above 24 KiB stays whole in the child's retained artifact, with role
reason `answer_over_budget`; it cannot qualify a contributor for synthesis.

Synthesis requires two distinct owned CLI results with successful exits, complete
capture, matching registered parent/identity/prompt and final records, valid
protocol/output, and whole nonblank answers within budget. Role bookkeeping comes
from owned CLI handles and validated records, not a lineage-scan guess. One failed
contributor does not cancel its peer; Coven collects useful peer output but does
not synthesize from an incomplete pair.

One absolute deadline, starting before preparation, covers contributor execution,
collection and synthesis dispatch. Child timeouts use the floored remaining
seconds as a secondary bound; no phase gets a fresh time budget. There may be no
time left for synthesis. Bounded cleanup/collection and final filesystem
persistence may finish later; this is not a universal kernel-I/O time guarantee.

#### Managed outcomes, retention and cancellation

Root records use `record_kind: "managed_run"` and
`workflow.kind: "two_contributors_synthesis_v1"`. `workflow.status` is `planned`
in preview, `running` initially, then `completed`, `partial`, `cancelled` or
`timed_out`. Final top-level statuses are `managed_completed`, `managed_partial`,
`managed_cancelled` and `managed_timed_out`. `workflow.roles` records each `role`,
`status` and `job_id`; `coordinator.outcome` is separate from workflow success.

Only qualified synthesis plus successful final persistence permits CLI exit 0.
Failed, oversized or malformed child results, cancellation and timeout produce
nonzero results; incomplete workflows retain a deterministic partial report and
their child artifacts. Whole available answers appear in the partial root report
only when they fit its 24 KiB budget; explicit omission notices link to retained
child answers otherwise. Nothing is silently discarded. Final persistence failure
is still a CLI error, not permission to retry. `task_verification` always remains
`not_performed`: workflow completion is not semantic task acceptance.

The root retains `prompt.txt`, `running.json`, `result.json`, `answer.txt`, role
inputs named `ROLE.prompt.txt`, and owned-CLI captures `ROLE.stdout.json` and
`ROLE.stderr.log` for dispatched roles. Leaf artifacts remain in their own private
job directories. `show` presents coordinator/workflow/role information separately
from leaf output, without a fabricated model; `show --json` remains metadata-only.

The coordinator can itself be a child. Each managed leaf registers as its direct
child, inspectable with `job children`. A coordinator at lineage depth 4 cannot
associate its leaves and returns partial before dispatch, with a diagnostic;
ancestry is not stripped to force success. An unavailable/detached association
also prevents managed dispatch. Ordinary uncoordinated leaf outcomes remain
independent of their observed children.

Root SIGINT/SIGTERM stops new dispatch and first sends SIGINT to live owned Coven
CLIs, allowing five seconds for cooperative cleanup, then escalates to SIGTERM
for one second and SIGKILL with a bounded final wait/reap. Only owned CLI/original
local-group observations are made. Backend sessions or remote work can outlive a
forced CLI; server cleanup, remote cancellation and universal quiescence remain
unconfirmed. A crash can leave an initial running record with planned roles: those
are unknown current states, not proof that a role never started. Child lineage
remains inspectable; there is no automatic restore or resume.

### Recorded parent-child associations

When an agent or its shell launches another `coven job run` in the **same
canonical workspace**, Coven can associate that new job with its immediate parent.
Association lookup uses the selected central store, not a workspace jobs scan;
version 1 context still binds the job to that same workspace.
Coven supplies a fresh, scoped `COVEN_JOB_CONTEXT` to the launched agent's child
environment; it does not alter global environment, user configuration or Djinn.
Ordinary subprocess inheritance is sufficient; there is no parent-selection flag.
Do not export this context globally: doing so can misattribute future jobs.

Registration is the child's durable initial `running.json`, written before its
backend launches. There is no parent-side index write or concurrent aggregate to
update. The child's `lineage` records `version`, `basis`, `association`, `job_id`,
`parent_job_id`, `root_job_id`, `depth`, `diagnostic` and `propagation`. This is
unauthenticated association data, **not** delegation or execution, cancellation,
review or verification permission. An agent or shell can drop or forge context;
coverage includes only registered records, not every launched agent or expected
fan-out.

Missing context makes a normal root. Malformed, unsupported, stale, non-UTF-8,
cross-workspace or invalid-depth context detaches the new job as a root with a
static diagnostic; ordinary execution remains allowed. Coven neither switches
workspace nor inspects a foreign context path. The detached job receives fresh
outgoing root context when representable, rather than forwarding invalid input.
Context is limited to 4 KiB and job IDs to safe ASCII. Roots have depth 0;
association can reach depth 4, then resets for the next job. This bounds tracking,
not execution. Edges are immediate: a root's query does not include grandchildren.

For ordinary single-agent jobs, `children` inspects registered direct children and
projects each matching latest `result.json` into independent outcomes. A child may be `process_succeeded` while
another is `not_completed` and the parent still exits 0: child results do not
change the parent's process outcome. Association inspection itself schedules or
cancels nothing. The explicit `--workers 2` coordinator above has its own synthesis
gate and owned-child stop behavior; neither implies general team completion.

### Children inspection and limits

`coven job children ID_OR_PATH [--json]` is a bounded, read-only snapshot of the
selected central store, not a recursive home/vault scan. Use an ID, current central
path or controlled migrated legacy alias. An unmigrated real legacy directory
reports `legacy_not_central`; `show` retains explicit-path read compatibility. It performs
no provider/PID checks, answer-body reads, writes or process restoration. Record
access is descriptor-anchored and no-follow; record files must be regular and
are opened nonblocking.

The JSON envelope has `contract: "coven.job-children.v1"`, `counts`, `children`
and `inspection` with `complete`, `tracking_available`, `reasons` and `limits`.
Child rows contain `job_id`, `status`, `diagnostic`, `process_outcome`, `exit_code`,
`process_succeeded`, `protocol_valid`, `output_complete`, `answer_available` and
`answer_partial`, plus liveness/verification nonclaims, never answer bodies.
Managed rows instead distinguish workflow/coordinator outcomes without pretending
the root is a backend process.
`recorded_running` means stale/unknown liveness, not proof of a running process.
These record reads are nontransactional, so concurrent updates can yield a partial
view. Missing, corrupt or conflicting child results remain visible as `unknown`
rows when the initial association is readable; parent failure does not hide children.

| Inspection bound | Limit |
| --- | --- |
| Immediate entries examined | 256, including bad/non-job entries |
| Each record | 1 MiB |
| Aggregate record reads | 8 MiB |
| Snapshot output | 512 KiB |

Exit 0 means complete inspection, even if a child failed. Partial, unavailable,
corrupt or limit-hit inspection returns exit 1 with snapshot diagnostics; invalid
directory operands can instead be refused. A busy workspace can repeatedly hit
these bounds; Coven does not prune retained data automatically.

Legacy jobs without lineage report tracking unavailable and exit 1, **not** zero
children. Old records and their apparent relationships are not backfilled or
inferred from timing or prose. Existing user jobs, including earlier parent/child
work, remain unchanged; associations apply to newly recorded jobs going forward.
Do not rerun or modify old user work merely to populate tracking.

### Human output and progress

A single-agent run prints agent, recorded model, workspace, duration and status, followed
by the actual multiline answer and concise retained-path/verification information
on stdout. Missing metadata is shown as not recorded. `process succeeded` is not
task verification; failed-job text is labelled as a partial answer and the job's
nonzero exit status is unchanged. Answers are plain text, not rendered Markdown;
there are no colors or spinner.

Printable Unicode, line feeds and tabs are preserved in displayed answers;
terminal controls, ANSI escapes, bidi controls and other nonprintable characters
are escaped. The escaped human view is capped at 2 MiB, with a retained-answer-path
notice if truncated. Display escaping never rewrites raw retained answers or records.

Human execution also attempts best-effort stderr progress: `Prepared` follows the
durable initial record, `Agent process started.` follows actual spawn, and a neutral
`Elapsed: Ns.` heartbeat is offered every five seconds. These are local custody
and timing observations, not model/provider progress or proof of provider
quiescence. Recorded child associations are inspected separately with `children`;
managed runs also report owned role starts and collected role results. Live
backend/subagent progress beyond those local workflow events is not provided.

Progress may be unavailable when redirected. TTYs, pipes and append redirects
such as `2>>log` are supported; nonappend regular-file redirects such as `2>log`
or `>log 2>&1` disable progress so final output is not clobbered. The writer uses
a separate nonblocking stderr handle, but makes no hostile-kernel-I/O guarantee.
If progress fails, stdout includes a compact note; the job result is unchanged,
and no retry is triggered. Dry runs have no progress, spawn or storage; their
human report summarizes effects and limits. `--json` disables progress entirely;
`--dry-run --json` retains the preflight metadata shape, without answer content.

## Data Flow

The single-agent leaf path (`--workers 1`, including managed role leaves) is:

1. Preflight resolves the selected agent on PATH, checks paths, limits and prompt
   contents, and records the absolute executable, planned arguments, inherited
   environment, prompt size/digest, limits and effect warnings. For Djinn, the
   planned session path is a placeholder; preflight creates nothing and does not
   read agent configuration or probe the backend version.
2. With `--dry-run`, Coven returns the preflight report and stops. Otherwise, it
   creates a retained `job-*` directory in the selected central store and writes
   the prompt and initial record before the spawn boundary.
3. Coven invokes the selected adapter below, using the project as its working
   directory and inheriting the environment except for fresh scoped job context.
   Prompt text never goes into argv.
   Coven makes no automatic retry or fallback; the backend may have its own retries.
4. Coven captures bounded stdout/stderr and interprets the selected agent's
   protocol and answer source. Retained text can be partial evidence.
5. Coven persists a final result and presents it in the selected output mode. A
   reaped process with exit 0, complete output, valid agent-specific protocol without a backend error, and
   nonblank extracted text permits CLI exit 0 and status `process_succeeded`.
   This is **not** task correctness, verification, review acceptance or completion
   of a coordinated team workflow; `task_verification` remains `not_performed`.

### Djinn: fresh native session (default)

Before launch, Coven creates a fresh private `session/` inside the job directory
with `request.md` containing the prompt and `djinn.toml` containing only the
workspace setting. It invokes `djinn session run ABSSESSION --fg --json` with
stdin closed. This runs the native agent with ordinary Djinn configuration,
instructions and tools, not a tool-free model call. Djinn's native `--json` has no
interactive permission gate; it is not automatic tool approval. Coven does not open a UI or
resume an existing session.

The adapter requires one whole JSON result with `status: "completed"`, nonblank
`session_id` and `model`, and exact expected `session_dir`, `summary_path` and
`request_path` values. The native projection has no turn directory or response
file: `turn_dir` and `response_path` must be null. Coven reads the answer only
from its locally constructed `session/summary.md`, subject to the answer bound;
it never follows an arbitrary returned answer path. Djinn clears `request.md`
during native processing, so Coven separately preserves the original `prompt.txt`.

Native session data is retained under the private job directory, but Djinn may
initially create a session in its global store before relocating the folder.
This is not storage isolation. Capture limits do not bound agent-written files,
including native session files or workspace changes.

### OpenCode: standalone JSON alternative

With `--agent opencode`, Coven invokes `opencode run --standalone --format json`.
Prompt bytes go to stdin followed by EOF. Coven parses stdout as newline-delimited
JSON and concatenates `text` events' `part.text` strings whose `part.type` is `text`.
The pinned public protocol reference below applies only to this adapter.

### Retained data and privacy

New Coven-managed job/session directories use mode 0700 and Coven-written artifact
files use mode 0600; native-agent writes are not covered by that file-mode claim.
The selected central app/store must be owned by the current user and private; unsuitable
types, symlinks or permissions are refused rather than repaired automatically.

Single-agent leaf artifacts (managed roots use the coordinator artifacts above):

| Artifact | Contents |
| --- | --- |
| `prompt.txt` | Actual submitted prompt bytes |
| `running.json` | Immutable initial record, not proof of current liveness |
| `result.json` | Initially the running record; replaced with the final result |
| `stdout.json` (Djinn) / `stdout.ndjson` (OpenCode) | Bounded raw protocol capture; may be partial or malformed |
| `stderr.log` | Bounded raw stderr capture |
| `answer.txt` | Extracted text, possibly empty or partial |
| `session/` (Djinn) | Retained native session, initially `request.md` and workspace-only `djinn.toml`; native output includes `summary.md` |

These are user-owned, retained product data, not disposable test artifacts. They
contain actual prompts and provider output and may include sensitive information.
Coven does not automatically clean them. Review access, backups, sharing and
manual retention/deletion deliberately. Failures before final persistence can
leave only some artifacts; do not assume every file exists.

### OpenCode public protocol reference

The OpenCode adapter's public source pin is
`ea6132668942ba9e49bbe2a9253a934e8f1c7c56`:

- [CLI arguments (`packages/cli-rs/crates/cli/src/args.rs`)](https://github.com/anomalyco/opencode/blob/ea6132668942ba9e49bbe2a9253a934e8f1c7c56/packages/cli-rs/crates/cli/src/args.rs)
- [Run command (`packages/cli-rs/crates/cli/src/commands/run.rs`)](https://github.com/anomalyco/opencode/blob/ea6132668942ba9e49bbe2a9253a934e8f1c7c56/packages/cli-rs/crates/cli/src/commands/run.rs)
- [Prompt execution and JSON events (`packages/cli-rs/crates/cli/src/run/prompt.rs`)](https://github.com/anomalyco/opencode/blob/ea6132668942ba9e49bbe2a9253a934e8f1c7c56/packages/cli-rs/crates/cli/src/run/prompt.rs)

The pin documents an adapter reference, not proof that the installed executable
is compatible. There is no required final event; `step_finish` ends a step, not
the job. Unknown event types are retained and counted but confer no answer or
completion semantics. Unknown compatibility is not readiness: unsupported flags,
malformed output or missing usable text fail without a compatibility fallback.

## Edge Cases

- Nonzero process exit, agent-protocol errors, missing answers, exceeded limits, incomplete capture,
  timeout and cancellation yield nonzero execution results. Retained text on such
  a result is partial, not success. Duplicate JSON keys, invalid UTF-8 and JSON
  nesting deeper than 16 are rejected. OpenCode top-level `error` events,
  unterminated lines and conflicting session IDs fail; its `retry` and tool-error
  events alone are not terminal backend errors. Djinn non-completed status,
  conflicting paths or unsupported turn/response projections fail without fallback.
- For a single-agent leaf, Ctrl-C (SIGINT) and SIGTERM request bounded graceful stopping, with a two-second
  grace before forced stopping and a bounded final wait. Coven records direct-child
  reaping and original local-process-group absence observations only.
- OpenCode's `--standalone` can start a private backend server that creates its own session.
  Local cleanup observations never confirm cleanup of all server descendants or
  remote cancellation; `server_cleanup_confirmed` and
  `remote_cancellation_confirmed` remain false.
- Hard kill, power loss or storage failure can leave running records and processes.
  Final-record persistence failure is a CLI error (`job_final_persist_failed`),
  even if execution already happened. An initial `running` record is ambiguous,
  not permission to retry. Inspect evidence and possible ongoing work manually;
  `show` neither resolves liveness nor restores execution.

## Example usage

Use an **existing** project and an **existing, reviewed** prompt file. This example
is preflight only: replace the paths with your selected inputs; do not create a
demo prompt or run a provider to check the documentation.

```sh
coven job run /project --prompt-file /task.txt --dry-run
```

This selects Djinn on PATH. To explicitly choose the supported OpenCode alternative
on PATH, still without executing:

```sh
coven job run /project --prompt-file /task.txt --agent opencode --dry-run
```

To preview the managed two-contributor/synthesis plan, shared-workspace warning,
deadline and direct-job count (not a monetary cap), still without execution:

```sh
coven job run /project --prompt-file /task.txt --workers 2 --dry-run
```

Use an existing task file within the managed 8 KiB bound. Only for a separately
approved real task, omit `--dry-run` while keeping `--workers 2`; that can launch
up to three direct agent jobs and incur provider charges. Afterward, inspect the
actual retained root without dispatching more work:

```sh
coven job show job-MANAGED_ROOT_ID
coven job children job-MANAGED_ROOT_ID --json
```

For the default single-agent path, review the preview's effects, inputs and limits.
To run the real task, omit `--dry-run`:

```sh
coven job run /project --prompt-file /task.txt
```

This command executes Djinn and may use paid providers or modify files; it is not
a documentation-validation command. Keep `--agent opencode` when selecting that
alternative. Coven uses Djinn's native configured model (the earlier live route
used `gpt-6.1-sol`); it does not select or discover a model catalog. The readable
summary supplies the retained job directory; `coven job list` supplies IDs for
new or migrated jobs. Replace ID placeholders with actual listed IDs. To inspect
an already retained record without execution:

```sh
coven job show job-EXISTING_ID
```

For automation, request record-only JSON explicitly; this example still does not
execute a provider:

```sh
coven job run /project --prompt-file /task.txt --dry-run --json
coven job show job-EXISTING_ID --json
```

For a newly recorded parent with lineage, inspect direct associations without
launching anything (substitute its actual job ID):

```sh
coven job children job-PARENT_ID
coven job children job-PARENT_ID --json
```

Inspect the result and retained answer, then independently review and verify any
workspace changes. No retry/resume command is provided by this interface.

## Related files

- [Job history](JOB_HISTORY.md) — central data home, bounded list/show/open and
  explicit legacy migration/recovery.
- [`src/main.rs`](../../src/main.rs) — CLI operands, defaults and output selection.
- [`src/jobs.rs`](../../src/jobs.rs) — preflight, protocol interpretation, storage
  and data-only inspection.
- [`src/job_process.rs`](../../src/job_process.rs) — Linux foreground transport,
  signal handling, output limits and local cleanup observations.
- [`src/jobs/presentation.rs`](../../src/jobs/presentation.rs) — bounded human
  output and best-effort stderr progress; retained records remain unchanged.
- [`src/jobs/lineage.rs`](../../src/jobs/lineage.rs) — scoped association context,
  immutable child registration and bounded direct-child inspection.
- [`src/jobs/managed.rs`](../../src/jobs/managed.rs) — fixed parallel contributors,
  gated synthesis, role prompts and coordinator records.
- [`src/jobs/managed_reader.rs`](../../src/jobs/managed_reader.rs) — bounded owned
  leaf result/answer consistency and eligibility checks, not authentication.
- [`src/jobs/managed_process.rs`](../../src/jobs/managed_process.rs) — current-Coven
  CLI supervision, shared deadline and bounded cooperative stopping.
- [`src/strict_json.rs`](../../src/strict_json.rs) — duplicate-key and depth checks.
- [Normal agent workflow](NORMAL_AGENT_WORKFLOW.md) — separate opt-in reporting
  for ordinary native invocations, not this job-launch interface.
