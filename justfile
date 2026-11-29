default:
    @just --list

format:
    cargo fmt --all

lock:
    cargo generate-lockfile --offline

fmt:
    cargo fmt --all -- --check

lint:
    cargo clippy --offline --locked --all-targets -- -D warnings

test-rust:
    CARGO_BUILD_JOBS=2 cargo test --offline --locked

test-rust-verbose:
    CARGO_BUILD_JOBS=2 cargo test --offline --locked -- --nocapture

# Active native wrapper/dev-utility regressions, not the historical legacy suite.
# Requires a built native CLI (test-rust builds it), or absolute COVEN_NATIVE_BIN.
# Python remains required for independent references and development/audit tooling.
test-python:
    PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s tests -q

test-retirement-tools:
    PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s tools/tests -q

test-web:
    node --test clients/web/*.test.mjs

test: test-rust test-python test-web test-retirement-tools require-retirement-ready

check: fmt lint test

# Build this checkout and atomically select a fresh immutable dev payload.
install:
    PYTHONDONTWRITEBYTECODE=1 python3 scripts/install_dev.py

test-dev-install:
    PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s tests -p test_dev_install.py -q

# Staged path only: never changes bin/coven or installs over an existing prefix.
install-native binary prefix:
    sh scripts/install-native.sh --binary {{quote(binary)}} --prefix {{quote(prefix)}}

test-native-install:
    CARGO_BUILD_JOBS=2 cargo test --offline --locked --test native_install

# Validate the frozen baseline and print counts without claiming retirement.
# Historical source audit requires local Git objects; never fetches or recaptures.
check-retirement-coverage:
    PYTHONDONTWRITEBYTECODE=1 python3 tools/retirement_coverage.py --check --summary

# Historical provenance and orthogonal runner-retirement policy, not native credit.
require-retirement-ready:
    PYTHONDONTWRITEBYTECODE=1 python3 tools/retirement_coverage.py --check --summary --require-retirement-ready

# Noncertifying historical inspection; not a substitute for the readiness gate.
inspect-retirement-history:
    PYTHONDONTWRITEBYTECODE=1 python3 tools/retirement_coverage.py --inspect-history

# Intentionally red while obligations remain unresolved; not part of check.
require-retirement-complete:
    PYTHONDONTWRITEBYTECODE=1 python3 tools/retirement_coverage.py --check --summary --require-complete
