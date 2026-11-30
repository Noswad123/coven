# Historical-Python retirement cutover — 2026-11-27

## Decision and completed boundary

All three phases in the [removal plan](../plans/PYTHON_REMOVAL.md) are done.
The user approved legacy Python API/test-execution retirement, then explicitly
approved deferring two explained UI failures. The [policy review](../../tests/retirement/reviews/historical_audit_cutover.json)
and [validation record](../../tests/retirement/reviews/historical_retirement_validation.json)
are `parent_approved`; validation is `passed_with_explicit_user_deferrals`.
Earlier dated records retain their original scopes and approvals as history.

The entire `runner/` tree is absent: **25 source modules, one tracked `.pyc` and
20 exact reviewed untracked caches** were deleted, plus **44 original test sources**.
No Python implementation was relocated, imported as a fallback or restored.
The 25 modules are separate from the preceding cumulative 49-helper metric.
Five independent source comparisons, two independent integration contracts and
development utilities intentionally remain Python; three source helpers remain.

Historical execution/import/library/private exception/kwargs/monkeypatch ABI
retires, not native CLI, persisted formats, public SDK or safety requirements.
All 941 identities have six disjoint historical cohort dispositions. This axis
does not claim that all unresolved methods are Python-only or newly native-covered.
`coverage.json` is byte-unchanged: **941 historical IDs / 44 sources; 90 mapped /
851 unresolved; A62/B29/C0/D850**. Independent helpers stay **4 active / 1 retired /
5 historical**. Active Python is **38 methods / 3 files** (wrapper 5, installer 21,
environment 12); **979** is historical-plus-active inventory, not current execution.
All five wrapper names and native callbacks remain; only two Python-ABI assertions retire.

## Verified history and current gates

All source bytes were verified as raw local Git data: **85 versions, 71 paths,
14 reachable commits, 2,452,353 bytes**, at historical anchor
`0f5af5af3d81827a995231771faa6e5c715adaee`. Registry commit/blob/size/SHA pins,
original ASTs, earlier source transitions and `active_oracle` remain read-only.
Actual prepare passed before deletion: 85 versions, 70 still-live tracked paths,
20 exact caches. Post-delete prepare fails as expected; final readiness passes.

The exact current consumer inventory binds **90 hashes / 528 observations /
494 specific allowances**, plus 34 declared current-module edges. Native evidence
binds **215 cohort pins / 168 unique Rust sources / 79 native test references**.
The whole canonical policy except its `review` key is approval-bound; policy pins
the typed review's complete bytes. Missing approval/policy/registry, evidence drift
or new consumers fail closed, not back to live-source mode.

From a checkout with local historical objects (examples only, not rerun for docs):

```sh
PYTHONDONTWRITEBYTECODE=1 python3 -B tools/retirement_coverage.py --check --summary --require-retirement-ready
PYTHONDONTWRITEBYTECODE=1 python3 -B tools/retirement_coverage.py --check --summary --require-complete
```

Readiness passes; completion remains intentionally red for 851 unresolved mappings,
no longer a source-retirement blocker. `--inspect-history` is metadata-only and
cannot certify. Optional `--historical-git-dir /absolute/verified/store.git` accepts
an explicit verified normal/bare local store, not aliases/grafts/alternates. No
network fetch fallback or archived-source execution occurs. Keep old registry
commits; do not squash away history without supplying an alternate verified store.
CI uses `fetch-depth: 0`, retains Python 3.14.8 and macOS/MSRV jobs; not proof they passed.
Default `just check` includes Rust/web, the remaining 38 Python methods, 155 audit-tool
tests and readiness. The unchanged `test-python` command no longer discovers 941 originals.

## Linux validation, failures and explicit deferrals

Native snapshot `cc44e92283de67b09048ffb4bfce35b2145abc0b` preserves the user's
qualified picker-target feature `803654bde39be0630fe60900acae50a7e7fa090d`;
no rollback or candidate-golden refresh. Actual tools were Rust/Cargo 1.99.1,
Python 3.14.8, Node 26.11.1 and Git 2.56.1, not new minimum requirements.

Initial full `cargo test --offline --locked -j2 --no-fail-fast -- --test-threads=2`
exited **101**. Library setup exceeded the Unix-socket path budget. Only harness
TMPDIR/XDG scratch paths changed; the full library rerun passed **1,636**, with
11 parent-driven auxiliary ignores. Two Kit UI workflows still failed:

- `tests/native_extensions_workflow.rs::generated_modules_report_through_actual_cli_and_normal_receiver`:
  Pi events arrived and observation became working, but Kit WORKING projection
  was missing. This combined Pi/OpenCode body includes OpenCode **not reached**.
- `tests/native_facts.rs::actual_fact_cli_normal_receiver_and_fake_kit_are_unknown_private_and_volatile`:
  Codex/Copilot metadata arrived unknown/redacted, but Kit projection was missing;
  fake Kit hit empty EOF and cleanup unwind/abort. Root cause remains **unclassified**.

The user explicitly deferred only these two bodies. Only ignore attributes were
added; bodies remain manual opt-ins, not invoked with `--ignored`. Other tests in
those targets remain enabled and passed **4 + 3**. No product/asset repair or passing
UI claim is made; the separate receipt-fixture record is not a diagnosis here.

Nonoverlapping current aggregate: **2,099 Rust passes / 0 current failures /
32 ignored** = 25 parent auxiliary entries + five existing opt-in producer checks
+ two user deferrals. Not a fresh single-command all-green run; children/overlaps
are not extra passes. All **26** former legacy integrations passed in the full run;
seven source-owner prerequisites, strict all-target Clippy and formatting passed.
Final standalone web: **152 passed / 2 Firefox-only skipped**, distinct from the
two UI deferrals. Active Python: **38 passed / 3 files**. Audit tools: **155 passed
earlier**, not rerun after ignore annotations; audited code remained unchanged.

## Source package and cleanup

Actual validation archive: **508 files / 31,444,186 raw bytes / 2,739,296 compressed**;
SHA256 `1445d2c7276d9c1fcd629c2fd090d6923afd6c7595bf3daf9636a04dd6c84b86`.
It precedes the new validation JSON; a later package may add that one review record,
and this documentation closeout is not that archive. It contains zero runner files,
original test sources or checkout integration drivers/data/tools; 18 source-layer
fixture files remain. A fresh extracted package passed **587 distinct source units
(580 + 7)** and two package tests; checkout package tests also passed two.
Do not add 587 to 2,099 or count repeated trees twice. ~187 MiB integration evidence
remains checkout-only, excluded by existing Cargo globs. Three independent source
Python helpers are intentionally packaged. The application needs no Git/history;
only the optional checkout historical auditor needs its local object store.

After owned children were stopped/reaped, both exact owned roots were removed:
`cutover-gate.bZ45LdXc` (~11 GB) and `c.5luqamww` under the disk-backed agent cache.
Source/index integrity and all 29 pre-existing bytecode files outside runner were
unchanged. Unowned `pn.HC9lGV`, other sessions (including `foodie-*`) and installed
caches were untouched; no claim that only one unowned directory remains.
No staging, commit, push, deployment, app restart, download or real-provider call.

## Remaining qualifications and entry points

Two explicit Kit UI deferrals, five existing external-producer opt-ins not run,
two Firefox skips, macOS/MSRV, real installation/upgrade, release and provider
qualification remain open; they do not restore runner or waive native contracts.
Intentional independent Python and optional historical mapping are separate work.
Use the [plan](../plans/PYTHON_REMOVAL.md), [ledger guide](../../tests/retirement/README.md)
and [development checks](../operations/DEVELOPMENT_CHECKS.md) for current status.
