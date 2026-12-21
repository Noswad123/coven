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

**Qualification:** central storage and history commands are installed; focused
validation and installed read-only/preview checks passed. One explicitly authorized
whole workspace history was migrated by same-filesystem rename, verifying retained
bytes, IDs, inodes, ownership, modes, existing lineage and old-path aliases without
record/path rewrites; directory timestamps and read atime need not remain identical.
Legacy records without lineage correctly remain tracking-unavailable. Editor launch
was checked with a stub, not a real editor; no provider or new agent job was run.
This qualifies that migration route, not every filesystem or proof of absent active
writers; the preview, stop-writers and recovery requirements below still apply.

## API / Interfaces

```text
coven job list [--limit LIMIT] [--json]
coven job show ID_OR_PATH [--json]
coven job children ID_OR_PATH [--json]
coven job open JOB_ID
coven job migrate WORKSPACE [--dry-run] [--json]
```

`list`, `show`, `children` and migration reports default to readable text; use
`--json` for automation. `open` starts an editor, not a metadata-only query.
Job execution remains `job run [WORKSPACE] --prompt-file FILE`, with workspace
defaulting to `.`; see the [execution guide](FOREGROUND_JOBS.md) for dry runs,
agent selection, managed workers, limits and execution warnings.

### List and inspect

`list` reads only the selected central store. Its `coven.job-list.v1` snapshot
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
conflicts require manual review, never overwrite or forced rollback.

A missing legacy root with a matching journal returns nonzero manual-review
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
- [`src/jobs.rs`](../../src/jobs.rs) — current-location reports, record reads and
  direct nvim launch.
- [Foreground jobs](FOREGROUND_JOBS.md) — execution, managed workflow, lineage,
  privacy and verification limits.
