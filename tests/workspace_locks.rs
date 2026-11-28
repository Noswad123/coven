#[cfg(unix)]
#[path = "support/integration_tasks_locks.rs"]
mod integration_tasks_locks;
#[cfg(unix)]
#[path = "support/integration_tasks_process.rs"]
mod integration_tasks_process;

#[cfg(unix)]
mod unix {
    use super::integration_tasks_locks;
    use coven::storage::WorkspaceGuard;
    use std::{fs, io, time::Duration};

    #[test]
    fn native_lock_probe() {
        let Ok(root) = std::env::var("COVEN_NATIVE_LOCK_PROBE") else {
            return;
        };
        if std::env::var("COVEN_INTEGRATION_TASKS_INDEPENDENT").as_deref() == Ok("1") {
            integration_tasks_locks::independent_probe(std::path::Path::new(&root));
            return;
        }
        match WorkspaceGuard::acquire(std::path::Path::new(&root), Duration::ZERO) {
            Ok(_guard) => {
                super::integration_tasks_process::announce("LOCKED");
                let mut release = String::new();
                io::stdin().read_line(&mut release).unwrap();
            }
            Err(error) if error.code() == "workspace_lock_busy" => {
                super::integration_tasks_process::announce("BUSY");
            }
            Err(error) => panic!("unexpected native lock failure: {error}"),
        }
    }

    #[test]
    fn existing_lock_does_not_create_and_wrong_root_tokens_are_rejected() {
        let root = super::integration_tasks_process::tempdir();
        fs::write(root.path().join("coven.json"), "marker").unwrap();
        assert!(WorkspaceGuard::existing(root.path(), Duration::ZERO).is_err());
        assert!(!root.path().join("state").exists());
        let guard = WorkspaceGuard::acquire(root.path(), Duration::ZERO).unwrap();
        guard.validate_for(root.path()).unwrap();
        let other = super::integration_tasks_process::tempdir();
        assert!(guard.validate_for(other.path()).is_err());
        assert!(WorkspaceGuard::existing(root.path(), Duration::ZERO).is_err());
        drop(guard);
        let again = WorkspaceGuard::existing(root.path(), Duration::ZERO).unwrap();
        assert_eq!(again.root(), root.path().canonicalize().unwrap());
    }

    #[test]
    fn managed_symlinks_cannot_redirect_native_lock_creation() {
        use std::os::unix::fs::symlink;
        let root = super::integration_tasks_process::tempdir();
        let outside = super::integration_tasks_process::tempdir();
        fs::write(root.path().join("coven.json"), "marker").unwrap();
        symlink(outside.path(), root.path().join("state")).unwrap();
        assert!(WorkspaceGuard::acquire(root.path(), Duration::ZERO).is_err());
        assert!(!outside.path().join(".workspace.lock").exists());
    }

    #[test]
    fn python_and_native_share_one_persistent_kernel_lock() {
        // Historical name retained. Python interop is historical-only; the
        // current gate uses an independent libc contender. See the assertion
        // ledger and original helper SHA in integration_tasks_locks.rs.
        integration_tasks_locks::run();
    }
}
