//! Native CLI init acceptance. Private faults stay in service/bootstrap units.
#[cfg(unix)]
#[path = "support/integration_workspace_init.rs"]
mod integration_workspace_init;
#[cfg(unix)]
#[path = "support/integration_workspace_init_refresh.rs"]
mod integration_workspace_init_refresh;
#[test]
#[cfg(unix)]
fn initial_workspace_cli_parity() {
    integration_workspace_init::run();
}

/// Self-exec fixture only; the existing parent exercises all three modes.
#[test]
#[cfg(unix)]
#[ignore]
fn native_init_barrier_probe() {
    integration_workspace_init::probe();
}

#[test]
#[cfg(unix)]
fn command_deadline_covers_inherited_pipes() {
    integration_workspace_init_refresh::descendant_pipe_regression();
}

/// Inert self-exec fixture: exits its leader while a child holds both pipes.
#[test]
#[cfg(unix)]
#[ignore]
fn native_inherited_pipe_probe() {
    integration_workspace_init_refresh::descendant_pipe_probe();
}
