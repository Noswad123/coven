//! Cooperative namespace admission. Each lease owns an independent open description.
use crate::error::{Error, Result};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Shared,
    Exclusive,
}

pub(super) struct HistoryLease {
    _directory: File,
}

fn fresh(root: &File) -> Result<File> {
    let fd = unsafe {
        libc::openat(
            root.as_raw_fd(),
            c".".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(Error("job_remove_store_busy"));
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(super) fn acquire(
    root: &File,
    mode: Mode,
    deadline: Instant,
    interrupted: &dyn Fn() -> bool,
) -> Result<HistoryLease> {
    let directory = fresh(root)?;
    let until = deadline.min(Instant::now() + Duration::from_secs(5));
    loop {
        if interrupted() {
            return Err(Error("job_remove_interrupted"));
        }
        if Instant::now() >= until {
            return Err(Error("job_remove_store_busy"));
        }
        let operation = match mode {
            Mode::Shared => libc::LOCK_SH,
            Mode::Exclusive => libc::LOCK_EX,
        };
        if unsafe { libc::flock(directory.as_raw_fd(), operation | libc::LOCK_NB) } == 0 {
            return Ok(HistoryLease {
                _directory: directory,
            });
        }
        if !matches!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EWOULDBLOCK | libc::EINTR)
        ) {
            return Err(Error("job_remove_store_busy"));
        }
        std::thread::sleep(
            Duration::from_millis(10).min(until.saturating_duration_since(Instant::now())),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> tempfile::TempDir {
        let parent = std::path::PathBuf::from(
            std::env::var_os("TMPDIR").expect("QA supplies disk-backed TMPDIR"),
        );
        assert!(
            parent.is_absolute() && !parent.starts_with("/tmp") && !parent.starts_with("/dev/shm")
        );
        tempfile::tempdir_in(parent).unwrap()
    }
    #[test]
    fn independent_descriptions_conflict_and_dropping_one_shared_lease_keeps_the_other() {
        let temp = fixture();
        let root = File::open(temp.path()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        let first = acquire(&root, Mode::Shared, deadline, &|| false).unwrap();
        let second = acquire(&root, Mode::Shared, deadline, &|| false).unwrap();
        let exclusive = fresh(&root).unwrap();
        assert_ne!(
            unsafe { libc::flock(exclusive.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        drop(first);
        assert_ne!(
            unsafe { libc::flock(exclusive.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        drop(second);
        assert_eq!(
            unsafe { libc::flock(exclusive.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        drop(exclusive);
        assert!(acquire(&root, Mode::Exclusive, deadline, &|| false).is_ok());
    }
    #[test]
    fn cancellation_and_expired_budget_never_acquire() {
        let temp = fixture();
        let root = File::open(temp.path()).unwrap();
        assert!(acquire(&root, Mode::Shared, Instant::now(), &|| false).is_err());
        assert!(
            acquire(
                &root,
                Mode::Exclusive,
                Instant::now() + Duration::from_secs(1),
                &|| true
            )
            .is_err()
        );
    }
}
