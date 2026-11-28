#[cfg(unix)]
#[path = "support/integration_execution_lifecycle.rs"]
mod integration_execution_lifecycle;

#[test]
#[cfg(unix)]
fn temporary_python_execution_lifecycle_cli_parity() {
    integration_execution_lifecycle::run_parent();
}

#[test]
#[cfg(unix)]
#[ignore = "independent libc contender, exercised by the lifecycle parent"]
fn lifecycle_independent_lock_probe() {
    integration_execution_lifecycle::independent_lock_probe();
}
