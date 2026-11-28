//! Acceptance uses the Cargo binary and compiled inert backends, never installed runtimes.
#[cfg(unix)]
#[path = "support/integration_lifecycle_runtime.rs"]
mod integration_lifecycle_runtime;

#[test]
#[cfg(unix)]
fn runtime_launch_workflow_and_python_oracle() {
    integration_lifecycle_runtime::run();
}

#[test]
#[ignore = "self-exec pipe-holder regression, exercised by the runtime parent"]
#[cfg(target_os = "linux")]
fn runtime_process_drain_probe() {
    integration_lifecycle_runtime::process_drain_probe();
}
