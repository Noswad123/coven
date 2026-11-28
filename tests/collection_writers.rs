#[cfg(unix)]
#[path = "support/integration_tasks_collection.rs"]
mod integration_tasks_collection;
#[cfg(unix)]
#[path = "support/integration_tasks_process.rs"]
mod integration_tasks_process;

#[test]
#[cfg(unix)]
fn native_and_python_capture_identical_evidence_under_shared_flock() {
    integration_tasks_collection::run(std::path::Path::new(env!("CARGO_BIN_EXE_coven")));
}

// Self-exec entry is inert unless the parent supplies its owned fixture root.
#[test]
#[cfg(unix)]
fn native_collection_publication_probe() {
    if let Some(root) = std::env::var_os("COVEN_COLLECTION_PROBE") {
        integration_tasks_collection::probe(std::path::Path::new(&root));
    }
}
