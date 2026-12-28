# Explicit job removal

[Guides](index.md) · [Job history](JOB_HISTORY.md) · [Foreground jobs](FOREGROUND_JOBS.md)

## Overview

**Destructive by default:** `coven job remove JOB_ID` deletes the selected job's
retained artifacts after admission. Add `--dry-run` for read-only preview.
It selects central histories; migrated jobs additionally require the completed,
consistent known-migration policy described below.
It does not remove workspaces, checkouts, branches, providers or attempt records,
and is not an age-based retention policy, multi-job prune or child cascade.

**Qualification:** the removal core passed an earlier focused source-build Linux
QA, strict release Clippy and independent source review checkpoint. Separately,
the destructive-default/`--dry-run` interface passed focused CLI, presentation
and private-history integration validation plus strict release Clippy. Those are
historical checkpoints, not pooled with the migration qualification below. Private-history
fixtures exercised real unlinking and admission/recovery behavior; no real user history was removed
or used for an out-of-fixture removal preview. This slice did not install the
feature or qualify the selected binary's removal commands; installation is a
separate user decision. Earlier job/attempt interoperability evidence is separate.
Linux Btrfs `statx` mount-ID behavior was exercised, but privileged foreign-mount
and ownership cases were not runtime-tested. Fault/unit/source coverage is not
exhaustive crash, hostile-filesystem or race proof. Older/noncooperating writers,
remote quiescence, secure erasure and reclaimed space remain outside these guarantees.

**Migration qualification:** migration-aware removal and retirement reporting
passed a fresh focused Linux source-build gate, strict release Clippy and source
review using private fixtures. Completed-batch removal preserved other jobs,
aliases, shared journal bytes and retained references; refusal, interrupted-alias
recovery and intentional-retirement reporting were exercised. This qualifies
those bounded paths, not every migration or hostile/race/power-loss condition.
No real migrated user history was removed, and this slice did not install or
qualify the selected binary. Earlier core/interface checkpoints remain separate.

## API / Interfaces

```text
coven job remove JOB_ID [--dry-run] [--json]
```

`--dry-run` reads existing state without creating a missing store, `.store.lock`,
removal directory or journal. It reserves nothing. Running without `--dry-run`
repeats admission under cooperative exclusive history access before deletion.
The former opt-in execution flag is rejected, with no compatibility alias.
The command accepts one safe central ID, not paths/aliases, multiple IDs or attempt
IDs. There is no force, cascade or attempt-remove option. Readable output is the
default; `--json` returns a `coven.job-removal.v1` metadata report, not prompt,
answer or session bodies.

Eligible preview, completed removal and an already-removed tombstone can exit 0.
Refusal or partial progress exits nonzero with diagnostics. Nonzero does **not**
mean rollback: check the outcome and phase before interpreting what remains.

## Admission and safety boundaries

- The selected ID must resolve directly in the selected central jobs store, with
  consistent typed initial/final records, a known terminal outcome and matching
  job identity. Running, stale-running, unknown, malformed or incomplete histories
  are refused, not made eligible by age. Otherwise-valid legacy terminal histories
  with lineage absent or null and absent control registration are also eligible;
  inconsistent identity metadata is not exempt. Explicit unreaped local cleanup
  or contradictory terminal facts are refused. Unknown remote quiescence is not
  itself a new admission gate or a local-active indicator.
- **Any `control.sock` entry refuses removal**, including a live/finalizing owner,
  stale socket, symlink or wrong-type entry. Supported registration must be valid
  if present. No owner is signaled or cancelled and there is no recorded-PID
  fallback. Endpoint absence is not global backend/provider/remote quiescence.
  This absence check also applies before further unlinking on retired-data resume,
  even when zero or one of the original job records remains.
- **Only completed consistent known migration scopes qualify.** Partial,
  incomplete, malformed, conflicting-namespace/node or unknown-scope evidence
  still refuses removal. The operation may unlink only the selected job's qualified
  reserved legacy symlink entries, not workspace files/directories, shared locks,
  other jobs/aliases or the shared migration journal. Arbitrary journal paths are
  not deletion permission; current descriptor-qualified scopes are required.
- Admission inventories job/attempt metadata and relationships. Active or uncertain
  same-workspace managed consumers or attempt targets block removal even when the
  selected child is terminal. Unreadable/inconsistent peer inventory also refuses
  admission; an incomplete scan is not treated as zero consumers.
  Other removal journals are strictly inventoried too, sharing the aggregate
  record-read budget; malformed or incomplete removal inventory is not ignored.
- Only supported current-user-owned objects on the same verified mount are
  admitted. FIFOs, sockets, devices, cross-mount objects, foreign ownership or
  unsafe permissions refuse the tree. Descriptor-based no-follow traversal never
  treats serialized body/workspace/artifact paths as deletion authority.
- Symlink entries in the selected tree are unlinked **as links**, without reading
  or deleting their targets. Hardlink contents are never overwritten. Parent,
  child and context-consumer records, copied input snapshots and attempt records
  remain intact; they may subsequently reference an absent job. Future `--from`
  reads of a removed ID fail rather than reconstructing it.

Close editors and unmanaged writers before actual removal. History-directory flock leases
coordinate current cooperating readers/writers; short reader access does not hold
a lock through provider execution. Older binaries, editors and malicious same-UID
processes do not honor this admission contract. No cross-version race, atomic
filesystem snapshot, authenticity or universal process-absence proof is claimed.

## Data Flow and interrupted removal

1. Preview or removal validates records, migration/consumer inventory and a bounded
   descriptor-tree inventory. Removal rechecks identities rather than using preview
   output as permission or a reserved plan.
2. Actual removal durably publishes a private journal at
   `JOBS_ROOT/.removals/JOB_ID/journal.json`. Its `prepared` phase records the
   selected directory identity, logical counts and any admitted migration guards
   before retirement.
3. A no-replace rename atomically retires the selected directory out of ordinary
   history into `JOBS_ROOT/.removals/JOB_ID/data` **before** bounded unlinking.
   Journal phases include `retired` and `purging`. Normal list/show/open by ID no
   longer finds the retired job, even if partial data still exists for inspection.
4. For migrated histories, verified legacy alias entries are unlinked and their
   parents synced, with durable per-guard progress, **after central retirement and
   before purging `data`**. Failure can leave retired data and dangling aliases;
   neither rollback nor alias repair occurs automatically.
5. Completion removes the retired tree and retains the minimal `removed` journal
   as a tombstone. It contains IDs, original device/inode identity, counts,
   timestamps, phase/progress and a static reason when applicable, not a filename
   inventory, workspace paths, prompts or answers. Journals are intentional
   persistent data, not temporary files to prune automatically.

### Migrated aliases and retirement evidence

The owning completed migration must bind the selected central ID/namespace and
original directory device/inode. Old migration documents did **not** record the
historical legacy-parent identity. Removal captures current safe parent descriptors
and ancestry guards now; this is not historical attestation or authority over all
workspace contents. Existing aliases must be symlinks with the exact selected
central-ID target. The link target string is checked, but never followed to read
or delete target contents.

An already-absent alias or missing legacy workspace/`.coven/jobs` can be benign
when safe qualified existing ancestors establish the absence. Nothing is created
to fill that gap. Ambiguous or redirected ancestors, wrong entry types, changed
guarded parents and scope/identity conflicts refuse admission or resume. Current
identity guards are not a mutable-directory-timestamp proof or malicious-same-user
race protection.

Preview JSON adds `migration.referenced`, `migration.aliases` rows with `location`
and `status`, and `migration.aliases_unlinked`. Alias unlink counts are separate
from selected job logical bytes and `progress.unlinked_objects`. The permanent
version-1 removal journal may add `migration_aliases`: scope/ancestry digests,
entry identity, missing-component count and state only, **not** paths, filenames
or bodies. Existing migration audit documents intentionally retain their old path
metadata and remain byte-unchanged; this is not global metadata erasure.

Migration preview, execution and recovery recognize matching physical retirement
state, original node and migration scope as `intentionally_retired` or
`intentionally_removed` rows/counts. They do not repair intentionally removed
aliases or resurrect data. Retired data with a still-dangling expected alias is
an interrupted state, not proof that all history links are healthy. Unexplained
missing data, wrong nodes or absent scope-bound tombstone evidence still refuse
with manual-review diagnostics; other live batch entries recover as before.

Interruption, SIGINT, failed unlink or failed sync after retirement can leave
partial data and a journal. Preserve them. An explicit repeat of **the same
`job remove JOB_ID` without `--dry-run`** can resume a validated known-safe removal after fresh
admission; there is no automatic retry, conflict override or restore. Identity
conflicts/`needs_review` require manual review, not forced deletion. Interruption
is not proof that the original job directory was restored or that nothing changed.
If all retired data is already gone but the journal still says `purging`, explicit
resume validates absence and syncs before completing the tombstone. It never
restores a source directory or deletes a replacement. Journal phase/reason may
still be updated to `needs_review` while a conflicting replacement remains untouched;
original identity/count fields do not become authority over the replacement.
An older ordinary version-1 tombstone without guards cannot authorize a newly
discovered migration reference. Rechecking a completed guarded tombstone requires
known aliases to remain absent; a reappeared alias yields `needs_review`, never
automatic unlinking of that replacement.

### Bounds

| Bound | Limit |
| --- | --- |
| Command budget / lock acquisition | 30 seconds / at most 5 seconds within that budget |
| Selected tree objects, including root | 10000 |
| Tree depth / each relative path | 128 / 4096 bytes |
| Each record / aggregate record reads | 1 MiB / 32 MiB |
| Job / attempt inventory | 4096 each |
| Migration journals | 128 |
| Known migration aliases | At most 128 within the shared command/read/output budgets |
| Other removal journals | 4096 |
| Serialized JSON report | 1 MiB, including pretty JSON and terminal LF |

Over-limit or unavailable inventory is refused rather than truncated into an
eligible decision. Source guards the actual pretty-JSON-plus-LF size and reserves
report headroom before mutation; migration-aware private-fixture QA passed.
`coverage.examined_removals` counts removal journals separately from
`coverage.examined_journals` for migration journals; both share the 32 MiB record budget.
Linux `statx` mount-ID support is required and fails closed when unavailable.
The budgets do not impose a universal bound on blocked kernel filesystem I/O.

Counts are logical selected-object/byte counts, **not reclaimed disk space**.
Removal is not secure erasure: backups, open descriptors, surviving hardlinks,
snapshots and provider copies can retain content. No timers or automatic pruning
are added, and attempt removal remains outside this feature.

## Example usage

These examples describe the source-build-qualified interface, not availability in
the currently selected binary. After separately updating/selecting a build containing
this feature, preview first; do not execute examples to validate documentation.
Qualification does not establish that any particular real history is eligible.
Choose an actual terminal ID from `coven job list` and replace
`job-SELECTED_ID` below. Preview first, with no removal:

```sh
coven job remove job-SELECTED_ID --dry-run
coven job remove job-SELECTED_ID --dry-run --json
```

Inspect eligibility, complete coverage, relations, any legacy alias scope and
refusal diagnostics. Only after deliberately approving deletion of **that job's
artifacts and listed qualified legacy alias entries**, and closing editors/unmanaged
writers, the following command mutates retained user data:

```sh
coven job remove job-SELECTED_ID
```

Do not apply to real history as a test, bypass a refusal or use this command to
cancel a job. Use [owner status/cancellation](JOB_HISTORY.md#status-and-cooperative-cancellation)
for that separate operation; a cancellation receipt still does not prove removal safe.

## Related files

- [`src/main.rs`](../../src/main.rs) — one-ID CLI, explicit dry-run preview and output selection.
- [`src/jobs/removal.rs`](../../src/jobs/removal.rs) — admission, inventory,
  retirement, bounded purge, journal and tombstone.
- [`src/jobs/history_admission.rs`](../../src/jobs/history_admission.rs) — cooperative
  shared/exclusive history-directory leases.
- [`src/jobs/control.rs`](../../src/jobs/control.rs) — endpoint/registration refusal,
  not PID or cancellation authority.
- [`src/jobs/store.rs`](../../src/jobs/store.rs) — selected store and migration-reference checks.
- [`src/jobs/retirement.rs`](../../src/jobs/retirement.rs) — nonmutating one-ID
  retirement evidence shared with migration, not repair or restore authority.
- [`src/jobs/migration.rs`](../../src/jobs/migration.rs) — completed migration
  scopes, qualified alias handling and intentional-retirement reporting.
