# Foreground jobs

[Guides](index.md)

## Overview

Foreground jobs are Coven's single-agent execution MVP: supply your own
prompt to a native agent, rather than a canned demo. Djinn on PATH is the default;
OpenCode on PATH is an explicit alternative with `--agent opencode`.
The implementation is Linux-only and accepts an existing project directory;
`coven init` is not required. Both agent paths are fixture-tested. A bounded live
smoke test also passed using installed Djinn with an explicitly configured
`gpt-6.1-sol` default; OpenCode remains fixture-tested only.

By default, `coven job run` launches **one foreground job** and retains its evidence.
Add `--dry-run` for read-only preflight, without spawning a process or creating
job storage. Output is human-readable by default; add `--json` for machine metadata.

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

## API / Interfaces

```text
coven job run WORKSPACE --prompt-file FILE [--agent djinn|opencode]
    [--timeout-seconds SECONDS] [--max-output-bytes BYTES] [--dry-run] [--json]
coven job show JOB_DIR [--json]
```

Both commands default to readable text. Use optional `--json` for scripts: it
prints only the original metadata record, without an answer string or progress;
the stored `result.json` format is unchanged. `run` requires a workspace and
prompt file; `--agent` defaults to `djinn`. Coven searches PATH for the selected
agent and reports its resolved absolute executable and agent in preflight.
Missing Djinn fails with `job_agent_not_found_on_path`, never an automatic fallback
to OpenCode; unknown agent names are refused by the CLI. Arbitrary agents are not
supported. The CLI has no executable-path flag. Preflight neither reads agent
configuration nor probes backend versions; executable identity is metadata, not attestation.

| Limit | Default / accepted values |
| --- | --- |
| `--timeout-seconds` | 600 seconds; integer 1–3600 |
| `--max-output-bytes` | 4194304 (4 MiB), shared across stdout and stderr; 1024–16777216 (16 MiB) |
| Prompt | At most 64 KiB; UTF-8 and nonblank after trimming |
| Djinn JSON result | At most 256 KiB, one whole JSON value |
| OpenCode JSON protocol line | At most 256 KiB, newline-terminated |
| Extracted answer | At most 1 MiB |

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

`show` reads `JOB_DIR/result.json` (up to 1 MiB), checks schema version 1 and
`task_verification: "not_performed"`, and displays metadata plus a bounded answer
from locally constructed `JOB_DIR/answer.txt`. It performs no agent/PATH discovery,
writes, provider contact, launch, restore, retry, resume or live-process check.
Missing, invalid, oversized, symlink or FIFO answers do not prevent display of a
valid record or its exit 0; that exit means successful inspection, not job success.
`show --json` reads only the original record and never reads the answer file.

### Human output and progress

A real run prints agent, recorded model, workspace, duration and status, followed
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
and timing observations, not model/provider progress, child-job tracking or proof
of provider quiescence. Structured nested-job progress is deferred.

Progress may be unavailable when redirected. TTYs, pipes and append redirects
such as `2>>log` are supported; nonappend regular-file redirects such as `2>log`
or `>log 2>&1` disable progress so final output is not clobbered. The writer uses
a separate nonblocking stderr handle, but makes no hostile-kernel-I/O guarantee.
If progress fails, stdout includes a compact note; the job result is unchanged,
and no retry is triggered. Dry runs have no progress, spawn or storage; their
human report summarizes effects and limits. `--json` disables progress entirely;
`--dry-run --json` retains the preflight metadata shape, without answer content.

## Data Flow

1. Preflight resolves the selected agent on PATH, checks paths, limits and prompt
   contents, and records the absolute executable, planned arguments, inherited
   environment, prompt size/digest, limits and effect warnings. For Djinn, the
   planned session path is a placeholder; preflight creates nothing and does not
   read agent configuration or probe the backend version.
2. With `--dry-run`, Coven returns the preflight report and stops. Otherwise, it
   creates a retained `.coven/jobs/job-*` directory under the project and writes
   the prompt and initial record before the spawn boundary.
3. Coven invokes the selected adapter below, using the project as its working
   directory and inheriting the environment. Prompt text never goes into argv.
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
Existing `.coven/jobs` storage must be owned by the current user and private; unsuitable
types, symlinks or permissions are refused rather than repaired automatically.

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
- Ctrl-C (SIGINT) and SIGTERM request bounded graceful stopping, with a two-second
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

Review the preview's effects, inputs and limits. To run the real task, omit `--dry-run`:

```sh
coven job run /project --prompt-file /task.txt
```

This command executes Djinn and may use paid providers or modify files; it is not
a documentation-validation command. Keep `--agent opencode` when selecting that
alternative. Coven uses Djinn's native configured model (the earlier live route
used `gpt-6.1-sol`); it does not select or discover a model catalog. The readable
summary supplies the retained job directory. To inspect
an already retained record without execution:

```sh
coven job show /project/.coven/jobs/job-EXISTING_ID
```

For automation, request record-only JSON explicitly; this example still does not
execute a provider:

```sh
coven job run /project --prompt-file /task.txt --dry-run --json
coven job show /project/.coven/jobs/job-EXISTING_ID --json
```

Inspect the result and retained answer, then independently review and verify any
workspace changes. No retry/resume command is provided by this interface.

## Related files

- [`src/main.rs`](../../src/main.rs) — CLI operands, defaults and output selection.
- [`src/jobs.rs`](../../src/jobs.rs) — preflight, protocol interpretation, storage
  and data-only inspection.
- [`src/job_process.rs`](../../src/job_process.rs) — Linux foreground transport,
  signal handling, output limits and local cleanup observations.
- [`src/jobs/presentation.rs`](../../src/jobs/presentation.rs) — bounded human
  output and best-effort stderr progress; retained records remain unchanged.
- [`src/strict_json.rs`](../../src/strict_json.rs) — duplicate-key and depth checks.
- [Normal agent workflow](NORMAL_AGENT_WORKFLOW.md) — separate opt-in reporting
  for ordinary native invocations, not this job-launch interface.
