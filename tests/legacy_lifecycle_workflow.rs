//! Native CLI acceptance with independently captured historical expectations.
#[cfg(unix)]
#[path = "support/integration_lifecycle_legacy.rs"]
mod lifecycle;
#[test]
#[cfg(unix)]
fn legacy_lifecycle_workflow_and_python_oracle() {
    lifecycle::run();
}

/// Self-exec-only inert process tree, exercised by the original parent.
#[test]
#[ignore]
#[cfg(unix)]
fn legacy_lifecycle_pipe_holder_probe() {
    lifecycle::pipe_holder_probe();
}
