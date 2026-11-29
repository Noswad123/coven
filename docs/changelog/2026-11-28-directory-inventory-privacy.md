# Directory-scoped inventory privacy — 2026-11-28

## Scope and source state

ARC-0014 implementation in branch `arc-0014-work-mac-inventory`, isolated worktree
`~/Projects/coven-arc-0014`, based on
`f879cccb6c08dfb6cfdf0df3aba6e021ad56bcb8`. The initial handoff was uncommitted;
the subsequent companion lint cleanup is commit
`60c5c5d5d0993604519b91d38b1db0a896fb4ff8`. The feature commit carrying this record
is separate from that cleanup and is for local source integration, not deployment.

The [profile contract](../architecture/DIRECTORY_INVENTORY_PRIVACY.md) describes
source minimization, strict SSH negotiation, output refusal and profiled cache/web
clearing. Ordinary endpoints keep their legacy behavior. No dependency, network
service, provider execution, native-session control or work-Mac deployment was added.

## Delivered and reviewed

- Source-local directory evidence retains both snapshot brackets and all returned
  process rows; supported positive outside observations preserve normal inventory.
- Restricted/unknown observations are projected before serialization, with closed
  provider-family hints, generic titles, opaque handles and class/reason sidecars.
- Required helper profile and exact policy acknowledgement prohibit silent legacy
  fallback; profile-wide output is refused before upstream reads.
- Gateway serving expiry/failure evicts profiled rows/references. Browser marker,
  request and generation fences clear retained rows and selected private DOM state.
- Static source/privacy review and separate cache/browser review found no remaining
  material findings after correction. Parent review covered config/CLI/transport.

The initial source review found test fixtures depended on ambient temporary paths
being inside native home and nonsymlinked. A shared RAII disk-backed fixture helper
fixed this without weakening production path checks. Added tests cover unusable
external `TMPDIR`, subprocess `HOME` independence, positive outside process-only
cards, fixed error-only acquisition failures, and actual classifier rechecks after
`.git` marker creation/type/inode changes.

## Initial parent feature validation

Linux x86-64; Rust **1.99.1**, Node **v26.11.1**. Commands ran offline with the
existing toolchain/registry caches, two Cargo jobs and at most two Rust test threads.
`RUSTUP_AUTO_INSTALL=0`, `TMPDIR`, `CARGO_TARGET_DIR`, and
`COVEN_PRIVACY_FIXTURE_PARENT` were scoped to one unique owned run. Distro OpenSSL
was explicitly selected with `OPENSSL_LIB_DIR=/usr/lib` and
`OPENSSL_INCLUDE_DIR=/usr/include` to avoid the host's unrelated Homebrew loader.

| Command | Result |
| --- | --- |
| `cargo fmt --all -- --check` | Passed |
| `cargo check --offline --locked -j2 --all-targets` | Passed; warnings in unchanged integration fixtures |
| `cargo test --offline --locked -j2 --lib observer:: -- --test-threads=2` | 237 passed |
| `cargo test --offline --locked -j2 --lib agent_discovery:: -- --test-threads=2` | 10 passed |
| `cargo test --offline --locked -j2 --lib agent_processes:: -- --test-threads=2` | 5 passed |
| `cargo test --offline --locked -j2 --test observer_gateway -- --test-threads=2` | 10 passed; 5 opt-in native-producer tests ignored |
| `node --test clients/web/*.test.mjs` | 152 passed; 2 optional Firefox tests skipped |
| `node --check clients/web/app.js` | Passed |
| `cargo clippy --offline --locked -j2 --all-targets -- -D warnings` | Failed in unchanged files; not a clean strict-lint gate |
| `git diff --check` | Passed |

These are the initial parent-run results, not totals added to overlapping implementer
runs or nested subprocess executions. They are focused feature/regression checks,
not execution of every Cargo integration or the entire Rust test suite.

Initial strict Clippy reported inherited `needless_borrow`, `filter_map_bool_then`,
`duplicate_mod`, `cloned_ref_to_slice_refs`, `double_ended_iterator_last` and
`type_complexity` diagnostics. Reported sites include `agent_management/unix.rs`,
`observer/metadata.rs`, `observer/attention.rs`, `actions/mutation/tests/frozen.rs`,
`agent_management_presentation.rs`, and shared ledger/test fixture modules. Those
files were not edited or lint-suppressed in the initial feature work. The all-target
check also reported signal-handler casts and an unused `PathBuf` fixture import.

## Subsequent lint resolution and final integration gate

The owner requested resolving lint before local integration. Companion commit
`60c5c5d` consolidates test-only shared helpers without changing test names or corpus
bytes, removes redundant borrows/clones and iterator/style warnings, and preserves
explicit decimal-string device/inode comparisons. Intentional orphan pipe holders
use native forks with only async-signal-safe child code and existing parent/group
reaping. No new lint suppressions or weakened assertions were introduced.
Independent static review found no material cleanup-specific issues.

Final validation on the same Linux/toolchain baseline:

| Command / scope | Result |
| --- | --- |
| `cargo clippy --offline --locked -j2 --all-targets -- -D warnings` | Passed with no diagnostics |
| `cargo fmt --all -- --check` | Passed |
| Build native CLI, then affected library suites in same target | 593 passed, 3 ignored |
| `cargo test --offline --locked -j2 --test observer_gateway -- --test-threads=2` | 10 passed, 5 ignored |
| `node --test clients/web/*.test.mjs` | 152 passed, 2 skipped |
| `node --check clients/web/app.js` | Passed |
| `cargo test --offline --locked -j2 --test legacy_lifecycle_workflow --test runtime_launch_workflow --test group_observation_workflow -- --test-threads=2` | Three parent tests passed; four self-exec entries ignored at top level and driven by their parents |
| `git diff --check` | Passed |

The affected library command selected `group_live::`, `djinn_live_observation::`,
`kitsune_observation::`, `ledger::`, `runtime::presentation::`, `task_delivery::`,
`task_mutation::`, `transport_gate::`, `storage::maintenance::`, `agent_management`,
`actions::mutation::` and `observer::`, with two test threads. Its 593 passes include
overlapping earlier feature tests; do not add those run totals together. The final
strict Clippy and lifecycle integration runs shared one owned target directory.

### Full-library limitation, independently established on baseline

`cargo test --offline --locked -j2 --lib -- --test-threads=2 --quiet` aborted in
unchanged `integration_runtime::unix::tests::normal_slow_commit_acknowledges_after_commit_without_retry`.
An isolated retry reproduced it. A separate unchanged-main run at `f879ccc`, after
building the native CLI in its same scoped target, also aborted in this exact test
with Cargo exit 101 / SIGABRT. It is present on the base, not introduced by this
feature or lint cleanup. Full-library success is not claimed.

The synthetic peer's `read_exact().unwrap()` gets `UnexpectedEof` at
`src/integration_runtime/unix/tests.rs:499`, the child-exit assertion fails at line
634, and `ReceiptKit::drop` panics on its thread join at line 544 during unwinding.
This fixture needs separate investigation; no assertion was weakened or skipped
to manufacture a green full suite.

## Earlier attempts and limits

Initial implementation verification found fixture compile errors and web fixture/
state issues; these were corrected before final verification. A first compile
attempt exceeded its 120-second tool deadline. A retry encountered the host's
Homebrew `libssl.so.4` loader selection; explicit scoped distro OpenSSL resolved
that prerequisite. Compilation/checks required no dependency or toolchain downloads.
The initial lint failure is preserved above as history; the subsequent strict gate
is clean. The full-library fixture abort remains unresolved.

Native macOS/APFS execution, MSRV, optional physical-browser coverage, installed
helper/gateway/browser compatibility, restricted-key configuration, company policy,
viewer/retention approval and a real LAN canary remain unqualified. Directory
association is not proof of session history, complete process coverage or DLP.

## Resource cleanup and operational boundary

Disk backing and capacity were verified on btrfs under the account cache. The final
owned run `arc14-parent.1W3z7M`, including builds and fixtures, was removed by the
exit trap after checks, including the failing Clippy command. Post-run directory
inspection confirmed its absence. Implementer-owned runs/fixtures were also cleaned;
unrelated existing runs and shared package/toolchain caches were left untouched.

Subsequent lint and baseline-verification run directories were cleaned after their
children stopped. Later runs disabled core dumps before executing tests. The first
full-library abort nevertheless left one OS-managed, root-owned compressed core,
**4,262,123 bytes**, whose exact-file removal was denied by permissions:

```text
/var/lib/systemd/coredump/core.coven-9d86bdf2d.1000.8200afe740a64f73a507c0c591f98c8e.1500876.1795913355000000.zst
```

This is an unresolved privileged-cleanup obligation, not intentional debug retention
or a claim that every artifact was removed. No escalation was attempted. It needs
operator removal of this exact owned file; do not blanket-clear system coredumps.

The owner authorized local commits and fast-forward integration only. No push,
installation, live SSH, work-Mac access, service restart or network change is part
of this delivery. Planning records hold the final local integration commit.
