//! Disposable, offline CLI oracle; never contacts a provider or running app.
#[cfg(target_os = "linux")]
#[path = "support/integration_tasks_checkpoints.rs"]
mod integration_tasks_checkpoints;
#[test]
#[cfg(target_os = "linux")]
fn checkpoint_guidance_cli_parity_and_no_effects() {
    integration_tasks_checkpoints::run(
        std::path::Path::new(env!("CARGO_BIN_EXE_coven")),
        "guidance",
    );
}
