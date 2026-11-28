#[cfg(unix)]
#[path = "support/integration_execution_inspection.rs"]
mod integration_execution_inspection;

#[test]
#[cfg(unix)]
fn python_execution_inspection_cli_parity() {
    integration_execution_inspection::run();
}
