# Integration dependency-layer closeout — 2026-11-27

## Layer closure, not Python retirement

One user-approved integration layer closes **all 26 former runner-backed Cargo
targets**, now native CLI/SDK workflows, and deletes all 26 old `tests/_*.py`
parent harnesses. Only `tests/_compat_values.py` remains; checkpoint retired earlier.
The [parent-approved full record](../../tests/retirement/reviews/integration_dependency_layer.json)
owns target lists, all 51 fixture identities, 26 retired-helper pins and measured
validation. This is not per-helper acceptance or a new original-method mapping.

Integration Python targets fell **28 → 2**, runner-backed **26 → 0**. Source runner
consumers were already zero: both Cargo legacy-dependency layers are **closed**.
Five independent source comparisons and three source Python helpers are unchanged;
`workers_readiness_native` and `value_compatibility` remain independent integration
targets. These five source plus two integration comparisons still require Python
under existing policy; neither independent integration target ran in this gate.

Cumulative removal: **57 + 26 = 83 counted source/integration sites**, plus one known
variable-executable site reported separately; **23 + 26 = 49 helpers**, including one
regeneration-only helper without invocation credit. All **25 runner modules / one
tracked `.pyc`**, original `test_*.py` files and production behavior are unchanged.
Ledger: **941 original / 90 mapped / 851 unresolved**; independent helper registry
**4 active / 1 retired / 5 total**, unchanged. Unresolved means review/disposition
remains, not 851 missing features; no original requirements are newly accepted.

## Independent evidence and retained contracts

Historical capture used explicit bytecode-free exports from
`a6ab8bfa27a069e21bb6126c1a40f453b5dae252`, Python **3.14.8 `-I -B`**, checking all
25 runner source hashes before import. Whole-fixture SHA-256, IDs and counts are
pinned. No candidate goldens or copied implementation; raw expected bytes and
revision/hash reconstruction remain independent of native results.

Real CLI transports use inert native fixtures, not installed providers. Actual
filesystem faults, publication, CAS, shared locks with independent OS contenders,
real races and death/reap remain live—not frozen outcomes. Python interoperability
and private Python faults are explicitly historical-only; five inspection and three
maintenance characterizations require native owner fault/capacity evidence. The
seven additional inspection-owner fault units were actually executed, not merely
found by name. Scoped metadata/human manifests, native private **0700** directories,
warning differences and limited timing profiles follow original assertion scope;
they are not permission to accept arbitrary candidate output.

Three independent scoped reviews accepted corrections for strict JSON/JSONL,
locally compiled ELF fixtures (not captured executables), UTF-8 canonical hashes,
atomic correlated IPC, full Git preservation and pipe-drain deadlines after leader
exit. Runtime owners corrected fixture path/root metadata only: no production
changes or golden rebaseline.

## One shared Linux gate

- **All 26 targets passed normally and strongly**: **41 top-level passes, zero
  failed**, 14 auxiliary entries ignored at top level but exercised by parents.
  Nested children, no-op probes and repeated runs are not extra feature counts.
- **587 distinct source-unit IDs = 580 base + 7 additional inspection-owner fault
  tests** passed in checkout **and** fresh extracted package, not 1,174 distinct
  passes. Two native package tests also passed in both trees.
- **53 audit-tool tests passed** after two stale deleted-helper fixtures became
  synthetic poisonous transitive-import cases. Core auditor unchanged; exact
  negative C-classification assertions were not weakened. Ordinary audit passed;
  `--require-complete` exited **1 solely for 851 unresolved obligations**.
- Formatting, whitespace and offline locked two-job all-target checking passed.
  A later `mkfifo(entry.mode as libc::mode_t)` portability cast is an identity on
  validated Linux and fixes the statically identified macOS u32/u16 mismatch;
  the gate was not rerun after that cast. No macOS/MSRV execution is claimed.

Strong isolation used bwrap with cleared environment and **eight native absolute
ENOENT checks before each test ELF**. Mounts were **98 exact files, six narrow
Rust/GCC/Git/linker-data prefixes and five individual Rust fixture text sources**
at original baked paths. No checkout tree, runner, general home, credentials, Python
runtime or broad bin/lib trees. Positive controls actually compiled/linked/executed
Rust, performed Git init/commit/HEAD reads, ran `sh -n` and exact-path CLI help.

The toolchain contains **14 inert `.py` data scripts**: this is scoped runtime
absence, not a no-`.py`-data or universal exec-denial claim. Rust **1.99.1** and Git
**2.56-family** were the actual environment, not new requirements; process fixtures
support the installed compiler and that Git family. Linux-only evidence does not
qualify full Rust/Python suites, independent integration targets, macOS, MSRV,
release/install/upgrade or real providers.

## Package boundary and evidence cost

The **51 new integration evidence files cost 196,359,346 bytes (~187.26 MiB) in the
checkout**. Explicit Cargo exclusion globs keep them out of the source archive;
new integration Rust drivers/support are also excluded by the existing contract.
This cost is not hidden and is not shipped. All **18 source-layer fixture files**
remain packaged. Integration targets are checkout tests, not package-suite claims.

Validation-time archive, before evidence-only closeout: **505 files / 31,328,398
uncompressed / 2,710,835 compressed bytes (~2.59 MiB)**, not a final-size promise.
Packaging ran outside Cargo tests; safe extraction, 502 payload byte comparisons
and `Cargo.toml.orig` comparison passed. Fresh source CLI/library builds and tests
used no runner, `.git`, optional tools or retired helpers; **zero integration-data
entries** or integration drivers/review were packaged.

## Cleanup and next phase

One shared disk-backed **~6.2 GiB** gate was reused across corrections, then fully
cleaned after children/groups stopped and reaped, including debug and extracted
package/source trees. No retained gate artifacts; unowned `pn.HC9lGV` untouched.
The parent's small coordination brief and its exact owned directory were also removed.
No staging, commits, deployment, app restart, downloads or provider calls.

Phase 2 is closed; Phase 3 is **historical-evidence audit cutover before runner
deletion**. Group native contract evidence and explicit legacy-only dispositions,
including original Python API/compatibility obligations and development recipes
(original tests still execute Python in `just check`). Preserve frozen original
identities/source hashes; do not create 851 per-method microtasks or delete runner
merely because Cargo has no legacy calls. Whole-repository Python freedom, removal
of original Python tests and optional tools, and release approval are not claimed.
See the [phase plan](../plans/PYTHON_REMOVAL.md),
[retirement policy](../plans/RUST_RETIREMENT.md) and
[ledger guide](../../tests/retirement/README.md).
