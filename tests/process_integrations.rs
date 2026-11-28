//! Public CLI acceptance. Private NativeRunner/supervisor fault gates live with
//! their owner; this launches the actual Cargo binary, never an installed coven.
#[cfg(unix)]
#[path = "support/integration_observation_process.rs"]
mod integration_observation_process;

#[test]
#[cfg(unix)]
fn temporary_python_process_integrations_cli_parity() {
    integration_observation_process::run(std::path::Path::new(env!("CARGO_BIN_EXE_coven")));
}
