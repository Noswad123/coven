//! Native CLI acceptance. Private publication/confirmation faults stay in SDK units.
#[cfg(unix)]
#[path = "support/integration_workspace_init_refresh.rs"]
mod integration_workspace_init_refresh;
#[cfg(unix)]
#[path = "support/integration_workspace_refresh.rs"]
mod integration_workspace_refresh;
#[test]
#[cfg(unix)]
fn state_commands_and_existing_workspace_refresh_parity() {
    integration_workspace_refresh::run();
}
