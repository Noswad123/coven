# Job history and migration

[Guides](index.md) · [Foreground jobs](FOREGROUND_JOBS.md)

## Overview

Coven keeps new job data in a central, persistent **data** directory, not a cache:
`${XDG_DATA_HOME:-$HOME/.local/share}/coven/jobs`. Unset or empty `XDG_DATA_HOME`
falls back to `$HOME/.local/share`; a relative data-home selection is refused.
The selected app/store directories must be current-user-owned and private; newly
created directories use mode 0700. There is no user-facing store-selection flag.

The workspace is where the agent works, not where Coven stores its job history.
New jobs do not write project `.coven` storage. Existing workspace histories move
only through explicit `job migrate`; until then they are not automatically listed
centrally. Data contains actual prompts, answers and native session files: review
access, backups and manual retention deliberately. Coven does not prune it.
The new [explicit job removal](JOB_REMOVAL.md) first cut **deletes by default** after
admission; use `--dry-run` to preview one central ID and any qualified migrated
alias scope without mutation.
The core passed earlier private-history Linux QA; the changed CLI separately passed
focused interface validation. It is not installed/selected-binary-qualified by this slice.
Earlier history/attempt evidence is separate. The completed-migration extension
passed its own focused Linux source-build private-fixture gate and source review;
this is not installation or eligibility proof for any particular real history.
Partial/conflicting/unsafe migration scopes remain refused. No age pruning,
child cascade or attempt removal is provided.

**Qualification:** central storage and history commands are installed; focused
validation and installed read-only/preview checks passed. One explicitly authorized
whole workspace history was migrated by same-filesystem rename, verifying retained
bytes, IDs, inodes, ownership, modes, existing lineage and old-path aliases without
record/path rewrites; directory timestamps and read atime need not remain identical.
Legacy records without lineage correctly remain tracking-unavailable. Editor launch
was checked with a stub, not a real editor; no provider or new agent job was run.
This qualifies that migration route, not every filesystem or proof of absent active
writers; the preview, stop-writers and recovery requirements below still apply.

**Control qualification:** `status`, `cancel` and list owner probes are installed
and passed focused inert-backend/second-CLI IPC validation. Installed checks of
legacy terminal history confirmed record-only fallback and no-action cancellation
without changing retained records. No live provider or real editor was used;
unwind-order coverage is source/mock evidence, not runtime IPC panic proof.
These checks do not qualify every host or provider, termination, remote quiescence
or protection from malicious same-UID processes.

The saved-answer `job run --from JOB_ID` path is installed and passed focused
inert-backend validation and installed read-only previews, leaving source history
unchanged. No live provider follow-up was run. See
[saved-answer follow-ups](FOREGROUND_JOBS.md#follow-up-using-a-saved-answer) for its
whole-input budget and untrusted-data limits. It does not modify source history,
resume a conversation or inherit source permissions/control.

The inline `--prompt` input alternative passed focused QA and source review with
inert-backend runtime checks. Installation and scoped public-command no-effects
checks also passed; no actual provider was used for this phase. See
[inline task privacy](FOREGROUND_JOBS.md#inline-tasks-and-privacy) before placing
sensitive text in process arguments or shell history.

The explicit implementation/automatic-review workflow passed focused inert-backend
QA and independent source review. Installation and scoped public-command no-effects
checks also passed; this is not live-provider or workflow-correctness qualification.
Runtime coverage limits are stated in the execution guide.
See [implementation and review evidence](FOREGROUND_JOBS.md#implement-then-automatically-review)
for repository prerequisites, captured artifacts and completion nonclaims. Existing
history commands inspect those managed records/reports without accepting the work
or resuming either stage.

Review-only `--workflow review` and the shared tree audit passed focused
inert-backend QA and independent source review. Installation and scoped local
public-command no-effects checks also passed.
Runtime FIFO/ignore fixtures passed, while exact audit caps and remaining-walk
feasibility retain unit-only boundary evidence, not large-tree CLI proof or
universal race/hostile-filesystem qualification. No live provider was used.
See [reviewing existing changes](FOREGROUND_JOBS.md#review-existing-changes) for
dirty-workspace capture, no-op refusal and the retained review handoff. History
commands inspect its `review_changes_v1` managed record and findings without
accepting the work or dispatching an implementer.

For an existing Yggdrasil-managed worktree, use the
[manual checkout-path handoff](FOREGROUND_JOBS.md#use-a-yggdrasil-managed-checkout).
History stays in Coven's central store and records the canonical workspace, not
checkout ownership or a Ygg UUID permission grant. Retained job status does not
authorize checkout cleanup. Bounded Linux source-build linked-Git fixtures passed
with inert backends using the existing workspace operand, without a production
runtime change or installation. Those manual fixtures alone do not establish installed-binary parity or Ygg
CLI/UUID, provisioning/lifecycle, macOS, live-provider or end-to-end qualification.

New [planned checkout attempts](CHECKOUT_ATTEMPTS.md) have a separate persistent
`coven/attempts` store and `attempt-OPERATION_UUID` lifecycle before any ordinary
job. Those commands passed source-build inert QA/source review, without installation
or installed-source parity qualification; installation is a separate approved action.
Separately, [bounded native-Ygg attempt interoperability](CHECKOUT_ATTEMPTS.md#overview)
was observed with source-built Coven and inert agents in an unconfigured-attachment
profile. It does not qualify native configured private attachments, providers or
general installed compatibility; supported configured attachments retain synthetic
receipt coverage rather than native private-file qualification.
`attempt show/status/cancel/open`
address attempts, while `job` commands remain unchanged. The workflow job link is
association data, not cross-workspace execution ancestry or cleanup authority.

## API / Interfaces

```text
coven job list [--limit LIMIT] [--json]
coven job show ID_OR_PATH [--json]
coven job children ID_OR_PATH [--json]
coven job status JOB_ID [--json]
coven job cancel JOB_ID [--json]
coven job open JOB_ID
coven job migrate WORKSPACE [--dry-run] [--json]
coven job remove JOB_ID [--dry-run] [--json]
```

Reports default to readable text; use `--json` for automation. `status` probes the
current owner; **`cancel` requests a stop**, not just inspection. `open` starts an
editor, not a metadata-only query. **`remove` deletes by default**; its read-only
preview requires `--dry-run`.
Job execution uses `job run [WORKSPACE]` with exactly one of `--prompt-file FILE`
or `--prompt TEXT`, including with `--from JOB_ID`; workspace defaults to `.`.
See the [execution guide](FOREGROUND_JOBS.md) for dry runs,
agent selection, managed workers, limits and execution warnings.

### List and inspect

`list` reads the selected central store and may probe retained running rows' local
owners. Its `coven.job-list.v1` snapshot
contains IDs, physical locations, recorded status, creation time, duration,
agent/model, workspace data, parent ID, kind and workers. Managed roots have a
null model rather than a fabricated coordinator model. `recorded_running` is
record data, not proof of a live process. No prompts, answers or session logs are
read; no providers, PIDs, other home directories, vaults or legacy locations are
discovered or scanned. A missing store is a healthy empty result and is not created.

| List bound | Limit |
| --- | --- |
| `--limit` | Default 50; integer 1–256 |
| Entries examined | 4096 |
| Each record | 1 MiB |
| Aggregate record reads | 32 MiB |
| Retained rows | At most 256 |
| Serialized output | 1 MiB, including pretty JSON and terminal LF |

Ordering is creation time descending, then ID ascending **within the examined
subset**. Check `coverage.complete`, `inspection.partial`, diagnostics and
`has_more`; a capped scan cannot claim the globally latest jobs. A display-limit
`has_more` alone is healthy. Malformed/unreadable jobs produce visible unknown
rows within the row budget and a partial exit 1, not a false healthy empty result.
Scan/read/output bounds also report partial coverage. A complete healthy list exits 0.

The recorded-status column stays unchanged; a separate owner view reports live
controller observations. Probes are limited to selected rows recorded as running
with supported control registration: at most 8 probes, 50 ms each and 250 ms
total. `owner.owner_state: "not_probed"` with reason `terminal_or_invalid`,
`legacy_or_invalid_registration` or `budget` is distinct from a probed but
unconfirmed owner. Check `probe_stats` separately from metadata coverage: a healthy
metadata list does not mean every owner was checked or is live. Probing is read-only
communication, without provider/PID queries or data-file rewrites; the 1 MiB
pretty-JSON-plus-LF bound is enforced after owner overlays as well.

`show` and `children` accept a central ID, its current physical path, or a
controlled migrated legacy alias. `show` also retains data-only compatibility
with an explicit, unmigrated real `WORKSPACE/.coven/jobs/job-ID` directory;
`children` reports `legacy_not_central` there until migration. Migration does not
add missing lineage: older jobs can still report `legacy_parent`/tracking unavailable.

ID queries never open workspace paths merely because a record contains them.
Historical `job_directory` and artifact strings remain data, not path authority.
Human output uses the resolved current location for browsing/retained paths;
`show --json` returns stored metadata only, with a terminal LF, and does not read
the answer or enrich the record with a dynamic child aggregate. Serialized legacy
paths may therefore differ from the current physical home after migration.
See [child inspection limits](FOREGROUND_JOBS.md#children-inspection-and-limits)
for outcome, partial-snapshot and liveness boundaries.

### Status and cooperative cancellation

`job status JOB_ID` combines retained status with a bounded probe of the actual
foreground Coven owner. `job cancel JOB_ID` requests that owner's existing local
stop path. Both take central IDs, not arbitrary PIDs or paths. There is no daemon
or global control service, and metadata alone never authorizes signaling a PID,
cascading through a lineage scan or killing a remote provider.

New jobs retain an optional static `control` registration with contract
`coven.job-control.v1`, `job_id`, `instance_id` and fixed endpoint `control.sock`.
It contains no live-state or PID claim. The owner serves a private AF_UNIX socket
inside the job directory using descriptor-anchored addressing, including for long
store paths. Peers must have the same effective UID, checked by kernel
`SO_PEERCRED`, with instance/challenge association and private store access.
This assumes cooperating same-user filesystem access, not protection from a
malicious same-UID process or authenticated delegation through record metadata.

The endpoint becomes ready only after the runtime owns its signal lease and has
durably published the initial record, not merely when the socket is bound. The
active owner polls independently of the five-second presentation heartbeat.
A confirmed owner means the Coven controller responded, not that a model is
actively working, the task is correct, or backend/remote work is quiescent.

JSON reports use `coven.job-status.v1` or `coven.job-cancel.v1`, separately from
stored result JSON. They distinguish `recorded_status`, `live_owner_phase`,
`effective_status`, `source`, `owner_state`, `diagnostic` and
`inspection.suggested_exit_code`. Live phases are `running`, `stopping` and
`finalizing`. `show --json` remains stored data only, without these dynamic overlays
or historical-record rewrites.

| Cancel `outcome` | Meaning |
| --- | --- |
| `requested` / `already_requested` | The active owner accepted a sticky request, or had already accepted one |
| `already_stopping` | Cleanup was already underway; its first stop reason is preserved |
| `already_finishing` | The final active checkpoint has passed; no retroactive cancellation |
| `already_recorded_terminal` | No owner confirmed; a valid terminal result is available, with no new action |
| `owner_unconfirmed` | No confirmed receipt or terminal result; outcome remains uncertain |

A receipt acknowledges handling of the request, **not termination or a published
cancelled result**. Repeated requests do not extend cleanup deadlines. If timeout
already initiated stopping, a later cancel does not relabel it. A lost receipt
can mean the owner already accepted the request: there is no automatic retry or
claim that cancellation did not happen. Observe `status` and retained results later.
Exit 0 means a confirmed owner response or valid recorded-terminal fallback, not
completed cancellation. Reports keep `termination_confirmed` and
`remote_cancellation_confirmed` false.

Finalization is irreversible after the last active control checkpoint. Late
requests return `already_finishing` without rewriting completed child/backend
facts; an unaccepted request can legitimately lose that race. An active root
cancel accepted before that checkpoint prevents `managed_completed`, even if
synthesis already returned a valid answer; actual child outcomes remain separate.
Cancelling a managed root stops new dispatch and its owned child Coven CLIs,
preventing synthesis when accepted before dispatch. An active cancellation accepted
by only one child does not cancel the root: it can collect its peer then finish partial. See
[managed cancellation limits](FOREGROUND_JOBS.md#managed-outcomes-retention-and-cancellation)
for cooperative stop escalation and unconfirmed backend/remote cleanup.

Unsupported/unreachable control with a record still marked running yields
`effective_status: "interrupted_or_unknown"`, unconfirmed ownership and exit 1,
not proof of failure, death or continued running. A valid recorded terminal result
is an exit-0 fallback with no new signal; supported endpoints are probed first,
even when terminal metadata exists, to handle finalization races. Legacy terminal
jobs without control registration remain queryable without rewriting their bytes.

On normal exit the owner removes only its own socket at the same inode. A crash
can leave a stale socket; failed connection is unconfirmed, not liveness proof.
Final-record persistence failure can leave immutable running metadata after local
cleanup and endpoint closure. None of these paths supplies retry/resume authority
or universal OS-stall, server-cleanup or remote-cancellation guarantees.

### Open in nvim

`job open JOB_ID` resolves the selected central job and invokes `nvim -- ACTUAL_DIR`
with direct arguments, the job directory as cwd and inherited terminal I/O and
environment. It resolves nvim on PATH before changing cwd; it uses no shell.
There is no model, agent, new TUI, configuration change or readiness probe.

Opening an editor is not read-only inspection: normal editor plugins and file
permissions apply, and you may deliberately edit records. It is not sandboxed;
edits can invalidate later inspection. Use `show --json` for record-only reads.

## Data Flow

New single-agent and managed jobs allocate central `job-*` directories. Managed
leaves share the selected store namespace. Scoped `COVEN_JOB_CONTEXT` version 1
still binds associations to the same canonical workspace; no extra environment
variable or manual global export is needed. The workspace remains the agents'
working directory and is recorded separately from storage.

Migration inventories only the explicitly supplied workspace's `.coven/jobs`,
validates terminal records and identities, then moves eligible job directories
into the selected central root **with the same IDs**. It uses same-filesystem
no-replace rename only: cross-filesystem moves and ID collisions are refused,
with no copying fallback or overwrite. Preflight blockers stop the whole workspace
batch before any job moves; apply is not a transaction and unexpected later I/O
failure can still leave a partial batch.

Each old per-job location becomes an absolute symlink to that exact ID in the
selected store. This keeps old file URLs, native paths and note links usable
while the workspace alias path exists. Central ID browsing does not depend on
keeping that workspace path. Aliases outside the selected store are refused.

Job trees move as opaque data: record JSON, JSONL, answer/session bytes, original
file modes, inodes and hardlinks are preserved, not rewritten. Directory timestamps
can change and reads may update atime. Existing lineage graphs remain intact;
jobs without lineage remain without it. Arbitrary application-relative native
paths are not universally relocatable; unsupported relative symlinks block migration.

## Edge Cases and safe migration

### Preview before moving

`job migrate` **acts by default**. Preview first with `--dry-run`; there is no
force/execute switch. Preview creates no store, locks, journals or aliases.
Before apply, stop all legacy job writers and editors, then freshly check local
users of the directories. Locks protect cooperating writers only; old binaries
do not honor the new locks. Coven does not prove all processes are absent.

Any current final record that is running, unknown, corrupt, unreadable or locally
unreaped/ambiguous blocks the whole workspace batch. Historical initial
`running.json` is normal when paired with a consistent terminal result. No age
heuristic makes ambiguous history safe. Unconfirmed server/remote quiescence is
not an active-process indicator and does not itself block terminal history, nor
does migration confirm remote cancellation or provider inactivity.

Inventory is bounded to 256 jobs, 10000 objects, 1 MiB per record and 32 MiB
aggregate reads; unsupported types, ownership or identity conflicts require review.
Sockets and other unsupported object types block migration, as do nonterminal
histories; a stale control endpoint is not permission to force a move.
No retention cleanup, history backfill, automatic JSON rewriting or deletion is
part of migration.

### Journaled recovery

Apply holds central and legacy store locks and writes durable per-workspace
journals under the central root's `.migrations`. Lock files and journals are
intentional persistent product data, not temporary files to clean up afterward.

If rename, alias creation or journal publication fails, retain destination data,
source state and journals. Stop writers, inspect the diagnostic, then rerun the
**same migration command for the same workspace and selected store** when safe.
Validated known missing aliases can be repaired at the recorded destination inode;
conflicts require manual review, never overwrite or forced rollback. The new
[migration-aware job removal](JOB_REMOVAL.md#migrated-aliases-and-retirement-evidence)
path instead recognizes scope/node-matched `intentionally_retired` and
`intentionally_removed` outcomes and does not repair their deliberately absent
aliases or resurrect data. This retirement extension passed scoped Linux
source-build private-fixture QA, without qualifying every recovery/race scenario.

An unexplained missing legacy root with a matching journal returns nonzero manual-review
diagnostics, not an empty successful migration. Do not recreate that root or
delete journals automatically. Recovery reuses its owning journal even at the
128-journal cap; already-migrated aliases are a no-op without a new journal.
New unrelated batches at the cap are refused rather than pruning history.

## Example usage

From an existing project, use an **existing reviewed** `task.txt`. Preview only:

```sh
coven job run --prompt-file task.txt --dry-run
```

The workspace defaults to the invocation directory. `task.txt` also resolves
there; Coven does not generate it. Omitting `--dry-run` executes the selected
agent and can incur charges or modify files, so do not do that to validate docs.

Browse retained history without launching a provider:

```sh
coven job list
coven job list --limit 50 --json
```

After copying an actual ID from the list, owner status can be inspected without
launching an agent or requesting a stop:

```sh
coven job status job-EXISTING_ID --json
```

**Only to stop a running job you deliberately select**, use the following mutating
control request, replacing `job-RUNNING_ID` with its actual ID. Do not run this
to validate documentation; afterward inspect status/results rather than treating
the receipt as termination proof:

```sh
coven job cancel job-RUNNING_ID
coven job status job-RUNNING_ID
```

Replace `job-EXISTING_ID` below with an actual ID from the list; it is not a
literal job to create. The first two commands read only; the last opens nvim:

```sh
coven job show job-EXISTING_ID
coven job children job-EXISTING_ID --json
coven job open job-EXISTING_ID
```

For an explicitly selected old workspace, preview migration without any moves:

```sh
coven job migrate /path/to/existing-workspace --dry-run --json
```

Only after qualification, review, stopping writers/editors and checking local
directory use, omitting `--dry-run` applies that move. Then use `job list` and
ID-based inspection; do not rerun old provider tasks to populate history.

## Related files

- [`src/main.rs`](../../src/main.rs) — default workspace and history CLI dispatch.
- [`src/jobs/store.rs`](../../src/jobs/store.rs) — data-home selection, private
  physical namespace, ID/path resolution and bounded listing.
- [`src/jobs/migration.rs`](../../src/jobs/migration.rs) — explicit opaque rename,
  compatibility aliases, terminal-history checks and journal recovery.
- [`src/jobs/control.rs`](../../src/jobs/control.rs) — foreground same-UID owner
  protocol, bounded status probes and cooperative cancel receipts.
- [`src/jobs.rs`](../../src/jobs.rs) — current-location reports, record reads and
  direct nvim launch.
- [Foreground jobs](FOREGROUND_JOBS.md) — execution, managed workflow, lineage,
  privacy and verification limits.
