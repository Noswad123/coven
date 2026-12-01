#!/usr/bin/env bash
# Owned focused offline validation. Optional second argument reuses an explicitly
# retained failed run; never select stale runs by age/glob.
set -euo pipefail
root=/home/jdawson/Projects/coven
cache=/home/jdawson/.cache/agent-test-runs
mode=${1:-all}
run=${2:-}
child=
valid_run() {
  local mounts mount unsafe
  [[ $run =~ ^/home/jdawson/[.]cache/agent-test-runs/arc0023[.][A-Za-z0-9]{8}$ ]] || return 1
  [[ ! -L $run && $(realpath -e "$run") == "$run" && $(stat -c %u "$run") == $(id -u) ]] || return 1
  [[ -d $run/tmp && -d $run/target && ! -L $run/tmp && ! -L $run/target ]] || return 1
  [[ $(realpath -e "$run/tmp") == "$run/tmp" && $(realpath -e "$run/target") == "$run/target" ]] || return 1
  # Reject nested mount aliases as well as symlinks and foreign-owned entries.
  mounts=$(findmnt -rn -o TARGET) || return 1
  while IFS= read -r mount; do
    [[ $mount != "$run" && $mount != "$run/"* ]] || return 1
  done <<< "$mounts"
  unsafe=$(find -P "$run" -xdev \( -type l -o ! -uid "$(id -u)" \) -print -quit) || return 1
  [[ -z $unsafe ]]
}
stop_child() {
  local signal attempt
  [[ -n $child ]] || return 0
  for signal in TERM KILL; do
    kill -"$signal" -- "-$child" 2>/dev/null || true
    kill -"$signal" -- "$child" 2>/dev/null || true
    for ((attempt=0; attempt<20; attempt++)); do
      if ! kill -0 -- "-$child" 2>/dev/null && ! kill -0 "$child" 2>/dev/null; then
        wait "$child" 2>/dev/null || true
        child=
        return 0
      fi
      sleep 0.1
    done
  done
  printf 'CLEANUP FAILED: owned process/group %s still present; retained %s\n' "$child" "$run" >&2
  return 1
}
cleanup() {
  code=$?
  trap - EXIT INT TERM
  if ! stop_child || ! valid_run; then
    printf 'CLEANUP FAILED: unsafe to remove owned run %s; inspect before exact cleanup\n' "$run" >&2
    (( code != 0 )) || code=1
    exit "$code"
  fi
  if (( code != 0 )); then
    du -sh -- "$run" || printf 'Unable to measure retained run %s\n' "$run" >&2
    printf 'DEBUG RETAINED %s (focused failure; reuse this exact run, remove after final checks)\n' "$run"
  else
    if ! rm -rf -- "$run" || [[ -e $run || -L $run ]]; then
      printf 'CLEANUP FAILED %s\n' "$run" >&2
      exit 1
    fi
    printf 'CLEANUP VERIFIED %s\n' "$run"
  fi
  exit "$code"
}
execute() {
  local status=0
  setsid "$@" &
  child=$!
  wait "$child" || status=$?
  if ! stop_child; then
    (( status != 0 )) || status=1
  fi
  return "$status"
}
# Allow controlled hygiene checks to exercise these exact functions without Cargo.
[[ ${BASH_SOURCE[0]} == "$0" ]] || return 0
[[ $mode == all || $mode == focused ]]
[[ $(stat -f -c %T "$cache") != tmpfs ]]
df -hT "$cache"
if [[ -z $run ]]; then
  run=$(mktemp -d "$cache/arc0023.XXXXXXXX")
  trap cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  mkdir "$run/tmp" "$run/target"
else
  # Explicit retained-run reuse only; reject traversal, aliases and symlinks.
  valid_run
  trap cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
fi
valid_run
printf 'OWNED RUN %s\n' "$run"
export TMPDIR="$run/tmp" CARGO_TARGET_DIR="$run/target" CARGO_BUILD_JOBS=2
export OPENSSL_LIB_DIR=/usr/lib OPENSSL_INCLUDE_DIR=/usr/include OPENSSL_NO_VENDOR=1
export PKG_CONFIG_LIBDIR=/usr/lib/pkgconfig:/usr/share/pkgconfig
unset OPENSSL_DIR LD_LIBRARY_PATH RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER CC CXX CFLAGS CXXFLAGS
[[ $PWD == "$root" ]]
execute cargo test --offline --locked --lib handoff_reporting:: -- --test-threads=2
if [[ $mode == all ]]; then
  execute cargo test --offline --locked --lib coordination:: -- --test-threads=2
  execute cargo test --offline --locked --lib context_packets:: -- --test-threads=2
  execute cargo clippy --offline --locked --lib -- -D warnings
  execute rustfmt --check --edition 2024 --config skip_children=true src/handoff_reporting.rs src/handoff_reporting/types.rs src/handoff_reporting/schema.rs src/handoff_reporting/projection.rs src/handoff_reporting/store.rs src/handoff_reporting/delivery.rs src/handoff_reporting/tests.rs src/coordination.rs src/coordination/authority.rs src/coordination/tests.rs src/lib.rs
fi
