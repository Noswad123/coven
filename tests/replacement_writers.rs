#[cfg(unix)]
#[path = "support/integration_tasks_process.rs"]
mod integration_tasks_process;
#[cfg(unix)]
#[path = "support/integration_tasks_replacements.rs"]
mod integration_tasks_replacements;

#[cfg(unix)]
mod unix {
    use super::integration_tasks_replacements;
    use coven::storage::{Delivery, WorkspaceGuard, atomic_replace_bytes};
    use std::{
        io::{self, BufRead},
        path::Path,
        time::Duration,
    };

    // Subprocess-only test protocol, not a production CLI or failpoint.
    #[test]
    fn native_replacement_probe() {
        let Ok(root) = std::env::var("COVEN_REPLACEMENT_PROBE") else {
            return;
        };
        if std::env::var("COVEN_INTEGRATION_TASKS_INDEPENDENT").as_deref() == Ok("1") {
            integration_tasks_replacements::independent_probe(Path::new(&root));
            return;
        }
        let guard = match WorkspaceGuard::acquire(Path::new(&root), Duration::ZERO) {
            Ok(guard) => guard,
            Err(error) if error.code() == "workspace_lock_busy" => {
                super::integration_tasks_process::announce("BUSY");
                return;
            }
            Err(error) => panic!("native replacement lock: {error}"),
        };
        super::integration_tasks_process::announce("LOCKED");
        for line in io::stdin().lock().lines() {
            let line = line.unwrap();
            if line == "release" {
                break;
            }
            let index: u32 = line.parse().unwrap();
            let mut bytes = format!("R{index:06}:").into_bytes();
            bytes.extend(std::iter::repeat_n(b'R', 262_144));
            assert_eq!(
                atomic_replace_bytes(&guard, Path::new("state/snapshot"), &bytes).unwrap(),
                Delivery::Committed
            );
            super::integration_tasks_process::announce(&format!("REPLACED {index}"));
        }
    }

    #[test]
    fn python_and_native_replacement_writers_share_lock_and_whole_snapshots() {
        // Historical name retained. Python interop is historical-only; current
        // coverage uses independent libc/flock + rename against native storage.
        // See integration_tasks_replacements.rs for the assertion ledger/SHA.
        integration_tasks_replacements::run();
    }
}
