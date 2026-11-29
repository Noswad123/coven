//! Small, physical, disk-backed fixtures independent of ambient HOME and TMPDIR.
use std::{
    ffi::CString,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(crate) struct Fixture {
    directory: Option<tempfile::TempDir>,
    home: PathBuf,
}

impl Fixture {
    pub fn new() -> Self {
        let home = super::native_home().expect("native account home for privacy fixtures");
        let fixture = Self::in_home(&home);
        assert_eq!(
            home, fixture.home,
            "positive source fixtures require a physical native account home"
        );
        fixture
    }

    pub fn in_home(home: &Path) -> Self {
        // Resolve only the fixture setup, never observations passed to production.
        let home = home.canonicalize().expect("existing fixture home");
        verify_storage(&home);
        // A scoped runner can own the whole subtree for signal-time cleanup too.
        let scoped = std::env::var_os("COVEN_PRIVACY_FIXTURE_PARENT")
            .map(|parent| {
                PathBuf::from(parent)
                    .canonicalize()
                    .expect("existing scoped fixture parent")
            })
            .filter(|parent| parent.starts_with(&home));
        let parent = if let Some(parent) = scoped {
            parent
        } else {
            let mut parent = home.clone();
            for component in [".cache", "agent-test-runs"] {
                parent.push(component);
                match std::fs::create_dir(&parent) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => panic!("create privacy fixture parent: {error}"),
                }
                parent = parent.canonicalize().expect("physical cache parent");
                assert!(
                    parent.starts_with(&home),
                    "fixture cache must remain beneath fixture home"
                );
                assert!(parent.is_dir());
            }
            parent
        };
        verify_storage(&parent);
        for component in parent.ancestors() {
            let metadata = std::fs::symlink_metadata(component).unwrap();
            assert!(metadata.is_dir() && !metadata.file_type().is_symlink());
        }
        let directory = tempfile::Builder::new()
            .prefix("arc14-fixture-")
            .tempdir_in(parent)
            .unwrap();
        Self {
            directory: Some(directory),
            home,
        }
    }

    pub fn path(&self) -> &Path {
        self.directory.as_ref().unwrap().path()
    }

    pub fn root_spec(&self, root: &Path) -> String {
        let relative = root
            .strip_prefix(&self.home)
            .expect("source-local fixture root");
        assert!(!relative.as_os_str().is_empty());
        format!("~/{}/", relative.to_str().unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(directory) = self.directory.take() {
            let path = directory.path().to_owned();
            if let Err(error) = directory.close() {
                if std::thread::panicking() {
                    eprintln!(
                        "privacy fixture cleanup failed at {}: {error}",
                        path.display()
                    );
                } else {
                    panic!(
                        "privacy fixture cleanup failed at {}: {error}",
                        path.display()
                    );
                }
            }
        }
    }
}

fn verify_storage(path: &Path) {
    for forbidden in ["/tmp", "/private/tmp", "/dev/shm"] {
        assert!(
            !path.starts_with(forbidden),
            "privacy fixtures cannot use temporary/RAM storage"
        );
    }
    let path = CString::new(path.as_os_str().as_bytes()).unwrap();
    let mut filesystem = std::mem::MaybeUninit::<libc::statfs>::uninit();
    assert_eq!(
        unsafe { libc::statfs(path.as_ptr(), filesystem.as_mut_ptr()) },
        0
    );
    let filesystem = unsafe { filesystem.assume_init() };
    #[cfg(target_os = "linux")]
    assert!(
        matches!(
            filesystem.f_type as u32,
            0x9123683e | 0xef53 | 0x58465342 | 0x2fc12fc1
        ),
        "fixture filesystem must be a recognized disk filesystem"
    );
    #[cfg(target_os = "macos")]
    assert!(
        matches!(
            unsafe { std::ffi::CStr::from_ptr(filesystem.f_fstypename.as_ptr()) }.to_bytes(),
            b"apfs" | b"hfs"
        ),
        "fixture filesystem must be a recognized disk filesystem"
    );
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    panic!("privacy fixture filesystem verification is supported on Linux and macOS");
    let mut space = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    assert_eq!(
        unsafe { libc::statvfs(path.as_ptr(), space.as_mut_ptr()) },
        0
    );
    let space = unsafe { space.assume_init() };
    assert!(
        u128::from(space.f_bavail) * u128::from(space.f_frsize) >= 16 * 1024 * 1024,
        "insufficient space for bounded privacy fixtures"
    );
}
