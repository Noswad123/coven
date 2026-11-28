#[cfg(unix)]
#[allow(dead_code)]
#[path = "support/integration_workspace_commands.rs"]
mod commands_support;
#[cfg(unix)]
#[path = "support/integration_workspace_directory.rs"]
mod directory_support;

#[test]
#[cfg(unix)]
fn configuration_assets_and_reviewed_refusal_match_python_oracle() {
    directory_support::run(std::path::Path::new(env!("CARGO_BIN_EXE_coven")));
}
