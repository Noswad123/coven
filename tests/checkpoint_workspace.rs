//! Linux filesystem/permission oracle, separate from pure checkpoint grammar tests.
#[cfg(target_os = "linux")]
#[path = "support/integration_tasks_checkpoints.rs"]
mod integration_tasks_checkpoints;
#[test]
#[cfg(target_os = "linux")]
fn checkpoint_workspace_cli_parity_and_no_effects() {
    integration_tasks_checkpoints::run(
        std::path::Path::new(env!("CARGO_BIN_EXE_coven")),
        "workspace",
    );
}
