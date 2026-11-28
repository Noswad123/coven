#[cfg(unix)]
#[allow(dead_code)]
#[path = "support/integration_workspace_commands.rs"]
mod task_writer_io;
#[cfg(unix)]
#[path = "support/integration_tasks_writers_json.rs"]
mod task_writer_json;
#[cfg(unix)]
#[path = "support/integration_tasks_writers.rs"]
mod task_writer_support;

#[test]
#[cfg(unix)]
fn usable_task_writer_cli_matches_python_and_shares_its_lock() {
    task_writer_support::run(std::path::Path::new(env!("CARGO_BIN_EXE_coven")));
}

#[test]
#[cfg(unix)]
#[ignore = "inert OS holder, exercised by the native writer parent"]
fn integration_tasks_writers_os_holder() {
    task_writer_io::os_holder_entry();
}
