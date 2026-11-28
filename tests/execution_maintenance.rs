#[cfg(unix)]
#[path = "support/integration_execution_maintenance.rs"]
mod maintenance;

#[test]
#[cfg(unix)]
fn python_execution_maintenance_cli_parity() {
    maintenance::run(env!("CARGO_BIN_EXE_coven"));
}

#[test]
#[cfg(unix)]
#[ignore = "independent OS contender; exercised by the maintenance parent"]
fn maintenance_independent_os_contender() {
    maintenance::os_contender();
}
