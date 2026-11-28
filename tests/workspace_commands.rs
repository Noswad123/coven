//! Historical complete outputs/effects, current native CLI and independent OS races.
#[cfg(unix)]
#[path = "support/integration_workspace_commands.rs"]
mod commands_support;

#[test]
#[cfg(unix)]
fn local_workspace_commands_match_python() {
    commands_support::run(std::path::Path::new(env!("CARGO_BIN_EXE_coven")));
}

#[test]
#[cfg(unix)]
#[ignore = "inert self-exec OS lock holder, exercised by the native parent"]
fn integration_workspace_commands_os_holder() {
    commands_support::os_holder_entry();
}
