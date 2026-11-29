# Receipt fixture accepts unsent connections — 2026-11-28

## Scope

Fix the inherited full-library abort discovered during directory-inventory privacy
validation. Developed on `fix-runtime-receipt-shutdown`, based on
`39804fc865f13caa1eaf34929dd67f0b8fb47d0a`. Only
`src/integration_runtime/unix/tests.rs` changes executable behavior, and it is test
code. Production receipt, storage, transport and runtime behavior are unchanged.

The [earlier validation record](2026-11-28-directory-inventory-privacy.md) preserves
the original failure and its independent reproduction on clean base `f879ccc`.
This record supersedes that failure as the current library-validation result, not
the older record's native-platform/deployment limitations.

## Root cause and correction

`view_call_guarded` opens a connection before final publication-fence/cancellation
checks. If those checks fail, it can legitimately close the socket with zero bytes
sent and `Delivery::Unsent`. The synthetic `ReceiptKit` peer incorrectly assumed
every accepted connection contained a request and unwrapped a zero-byte EOF.

The peer thread's panic killed the fixture. Later presentation shutdown reported
`io_error`, correctly failing the child-success assertion. During unwind, fixture
`Drop` unwrapped the failed worker join, causing a second panic and SIGABRT. Bounded
child diagnostics established that the receipt itself had committed successfully;
the lost synthetic presentation peer caused the unexpected runtime exit.

The fixture now:

- Treats EOF before the first byte as no request, without counting or replaying it.
- Still rejects partial frames, malformed JSON, unknown methods, oversized frames,
  timeouts and other connection errors. Interrupted reads preserve normal retry.
- Keeps worker validation failures fatal during normal teardown, but does not
  replace an already-unwinding primary failure with another destructor panic.
- Reads bounded child stderr/status before asserting shutdown success, preserving
  trace-limit and content-leak checks.
- Retains all commit-before-ack, exact mutation-count, durable/volatile separation,
  no-retry, timed-out admission and clean shutdown assertions. The timed-out report
  additionally must exit unsuccessfully.

Three regressions cover actual post-connect fence/cancellation failures followed
by a successful request, frame/IO boundaries, and fatal malformed protocol behavior
without masking a primary unwind. Tests use inert local peers, not live user
sessions or installed providers. Independent static review found no material issues
or weakened assertions.

## Validation

Linux, Rust/Cargo **1.99.1**; offline locked dependencies, two build jobs and at most
two test threads. CLI and library tests shared the same unique target directory.
`RUSTUP_AUTO_INSTALL=0`, `TMPDIR`, `CARGO_TARGET_DIR`, and
`COVEN_PRIVACY_FIXTURE_PARENT` were scoped. Distro OpenSSL was selected through
`OPENSSL_LIB_DIR=/usr/lib` and `OPENSSL_INCLUDE_DIR=/usr/include`.

| Command | Result |
| --- | --- |
| `cargo build --offline --locked -j2 --bin coven` | Passed |
| `cargo test --offline --locked -j2 --lib integration_runtime::unix::tests::normal_slow_commit_acknowledges_after_commit_without_retry -- --exact --test-threads=1` | Passed five consecutive runs, each exercising zero, 300 ms and 1,100 ms commit delays |
| `cargo test --offline --locked -j2 --lib integration_runtime:: -- --test-threads=2` | 24 passed |
| `cargo test --offline --locked -j2 --lib -- --test-threads=2 --quiet` | 1,634 passed, 11 ignored, no failures |
| `cargo clippy --offline --locked -j2 --all-targets -- -D warnings` | Passed without diagnostics |
| `cargo fmt --all -- --check` | Passed |
| `git diff --check` | Passed |

The isolated repeats and integration-runtime subset overlap the full library run;
do not add those totals. One pre-fix diagnostic run failed as expected, exposing
the child `io_error` without a destructor abort. All post-fix checks above passed.
Cargo integration targets were compiled/linted, not all executed. Native macOS,
MSRV, installed services, physical-browser and work-Mac acceptance remain separate.

## Artifacts and remaining operator obligation

Both test runs verified disk-backed btrfs cache storage and set **soft and hard
core limits to zero before builds/tests and children**. Owned build/fixture runs
and processes were cleaned on success/failure; no debug output was retained and no
new OS core was produced. Other caches and existing runs were left untouched.

The root-owned core from the earlier, pre-fix full-suite abort remains a separate
privileged-cleanup obligation. Its owner, single-link inode and **4,262,123-byte**
size were rechecked; noninteractive exact-file removal was blocked because sudo
requires a password:

```text
/var/lib/systemd/coredump/core.coven-9d86bdf2d.1000.8200afe740a64f73a507c0c591f98c8e.1500876.1795913355000000.zst
```

No password was requested/handled, alternative privilege bypass attempted, core
contents read, global coredump policy changed, or unrelated file removed. An
authorized operator must remove only this recorded file; all-artifact cleanup is
not claimed until actual removal is verified.

No deployment, service restart, SSH, network reconfiguration, provider call or
work-Mac access is part of this correction.

## Source references

- [Transport pre-send fence/cancellation](../../src/observation_socket.rs)
- [Receipt fixture and regressions](../../src/integration_runtime/unix/tests.rs)
- [Resource-bounded development checks](../operations/DEVELOPMENT_CHECKS.md)
