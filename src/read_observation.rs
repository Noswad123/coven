//! Call-local consumed reads, not a capability or a post-callback snapshot.
//! Only the final equality checker runs after the callback phase has ended.
use crate::{Result, error::require};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ffi::{CString, OsString},
    fs::{self, File, Metadata},
    io::Read,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::MetadataExt,
    },
    path::{Component, Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
const MAX_PATHS: usize = 2048;
const MAX_BYTES: usize = 256 * 1024 * 1024;
const MAX_CAPTURES: usize = 4;
const MAX_AUTHORITIES: usize = 64;

#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    mode: u32,
    directory: bool,
    uid: u32,
    gid: u32,
    links: u64,
    len: u64,
}
impl Stamp {
    fn of(m: &Metadata) -> Self {
        Self {
            device: m.dev(),
            inode: m.ino(),
            mode: m.mode(),
            directory: m.file_type().is_dir(),
            uid: m.uid(),
            gid: m.gid(),
            links: if m.is_file() { m.nlink() } else { 0 },
            len: if m.is_file() { m.len() } else { 0 },
        }
    }
}
struct Entry {
    stamp: Option<Stamp>,
    bytes: Option<Vec<u8>>,
    names: Option<Vec<OsString>>,
    anchored: bool,
}
pub(crate) struct Observation {
    entries: BTreeMap<PathBuf, Entry>,
    bytes: usize,
    deadline: Instant,
    stop: Arc<AtomicBool>,
    settlement: bool,
    authorities: Vec<Rc<Cell<bool>>>,
    failed: Cell<Option<&'static str>>,
}
thread_local! {
    static READS: RefCell<Vec<Rc<RefCell<Observation>>>> = const { RefCell::new(Vec::new()) };
}
pub(crate) struct Capture {
    reads: Rc<RefCell<Observation>>,
}
impl Capture {
    pub(crate) fn begin_settlement(deadline: Instant, stop: Arc<AtomicBool>) -> Result<Self> {
        let capture = Self::begin(deadline, stop)?;
        capture.reads.borrow_mut().settlement = true;
        Ok(capture)
    }
    pub(crate) fn begin(deadline: Instant, stop: Arc<AtomicBool>) -> Result<Self> {
        let reads = Rc::new(RefCell::new(Observation {
            entries: BTreeMap::new(),
            bytes: 0,
            deadline,
            stop,
            settlement: false,
            authorities: Vec::new(),
            failed: Cell::new(None),
        }));
        reads.borrow().budget()?;
        READS.with(|stack| -> Result<()> {
            require(
                stack.borrow().len() < MAX_CAPTURES,
                "read_observation_nesting",
            )?;
            stack.borrow_mut().push(reads.clone());
            Ok(())
        })?;
        Ok(Self { reads })
    }
    pub(crate) fn finish(self) -> Result<Observation> {
        let budget = self.reads.borrow().budget();
        if let Err(error) = budget {
            failed(&error);
            return Err(error);
        }
        READS.with(|stack| -> Result<()> {
            let mut stack = stack.borrow_mut();
            require(
                stack
                    .last()
                    .is_some_and(|last| Rc::ptr_eq(last, &self.reads)),
                "read_observation_scope",
            )?;
            stack.pop();
            Ok(())
        })?;
        // Drop removes only an active scope; the retained observation has no
        // callback or reference to the dynamic capture stack.
        let mut reads = self.reads.borrow_mut();
        Ok(Observation {
            entries: std::mem::take(&mut reads.entries),
            bytes: reads.bytes,
            deadline: reads.deadline,
            stop: reads.stop.clone(),
            settlement: reads.settlement,
            authorities: reads.authorities.clone(),
            failed: Cell::new(reads.failed.get()),
        })
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        READS.with(|stack| {
            stack
                .borrow_mut()
                .retain(|entry| !Rc::ptr_eq(entry, &self.reads))
        });
    }
}
fn record(
    path: &Path,
    stamp: Option<Stamp>,
    bytes: Option<&[u8]>,
    names: Option<&[OsString]>,
    anchored: bool,
) -> Result<()> {
    READS.with(|stack| -> Result<()> {
        let stack = stack.borrow();
        let result = (|| -> Result<()> {
            for reads in stack.iter() {
                let mut reads = reads.borrow_mut();
                reads.budget()?;
                let added = bytes
                    .filter(|_| reads.entries.get(path).is_some_and(|e| e.bytes.is_none()))
                    .map_or(0, <[u8]>::len);
                require(reads.bytes + added <= MAX_BYTES, "read_observation_limit")?;
                // Check all old pins before changing accounting or promoting a
                // metadata-only entry to its first consumed byte observation.
                if let Some(prior) = reads.entries.get(path) {
                    require(prior.stamp == stamp, "read_observation_changed")?;
                    if let (Some(old), Some(bytes)) = (&prior.bytes, bytes) {
                        require(old.as_slice() == bytes, "read_observation_changed")?;
                    }
                    if let (Some(old), Some(names)) = (&prior.names, names) {
                        require(old.as_slice() == names, "read_observation_changed")?;
                    }
                }
                reads.bytes += added;
                if let Some(prior) = reads.entries.get_mut(path) {
                    prior.anchored |= anchored;
                    if prior.bytes.is_none() {
                        prior.bytes = bytes.map(<[u8]>::to_vec);
                    }
                    if prior.names.is_none() {
                        prior.names = names.map(<[OsString]>::to_vec);
                    }
                } else {
                    let len = bytes.map_or(0, <[u8]>::len);
                    require(
                        reads.entries.len() < MAX_PATHS && reads.bytes + len <= MAX_BYTES,
                        "read_observation_limit",
                    )?;
                    reads.bytes += len;
                    reads.entries.insert(
                        path.into(),
                        Entry {
                            stamp: stamp.clone(),
                            bytes: bytes.map(<[u8]>::to_vec),
                            names: names.map(<[OsString]>::to_vec),
                            anchored,
                        },
                    );
                }
            }
            Ok(())
        })();
        if let Err(error) = &result {
            // An ignored failed read must not leave any active outer/inner
            // capture usable as a complete observation.
            for reads in stack.iter() {
                reads.borrow().remember(error);
            }
        }
        result
    })
}
pub(crate) fn active() -> bool {
    READS.with(|stack| !stack.borrow().is_empty())
}
pub(crate) fn check() -> Result<()> {
    let result = READS.with(|stack| -> Result<()> {
        for scope in stack.borrow().iter() {
            scope.borrow().budget()?;
        }
        Ok(())
    });
    if let Err(error) = &result {
        failed(error);
    }
    result
}
pub(crate) fn settlement_active() -> bool {
    READS.with(|stack| stack.borrow().iter().any(|scope| scope.borrow().settlement))
}
pub(crate) fn authority(pin: Rc<Cell<bool>>) -> Result<()> {
    READS.with(|stack| -> Result<()> {
        let stack = stack.borrow();
        let result = (|| -> Result<()> {
            require(pin.get(), "read_observation_authority_retired")?;
            for scope in stack.iter() {
                let mut scope = scope.borrow_mut();
                scope.budget()?;
                // Within each capture, the issued Rc identity is the issuer/epoch
                // pin. Equal boolean values from distinct issuers are NOT aliases.
                if scope.authorities.iter().any(|old| Rc::ptr_eq(old, &pin)) {
                    continue;
                }
                require(
                    scope.authorities.len() < MAX_AUTHORITIES,
                    "read_observation_authority_limit",
                )?;
                scope.authorities.push(pin.clone());
            }
            Ok(())
        })();
        if let Err(error) = &result {
            for scope in stack.iter() {
                scope.borrow().remember(error);
            }
        }
        result
    })
}
pub(crate) fn absent(path: &Path) -> Result<()> {
    record(path, None, None, None, false)
}
fn failed(error: &crate::Error) {
    READS.with(|stack| {
        for scope in stack.borrow().iter() {
            scope.borrow().remember(error);
        }
    });
}
pub(crate) fn metadata(path: &Path, m: &Metadata) -> Result<()> {
    if !active() {
        return Ok(());
    }
    let result = require(!m.file_type().is_symlink(), "read_observation_symlink")
        .and_then(|()| record(path, Some(Stamp::of(m)), None, None, false));
    if let Err(error) = &result {
        failed(error);
    }
    result
}
pub(crate) fn directory(path: &Path, opened: &File) -> Result<()> {
    if !active() {
        return Ok(());
    }
    let result = (|| {
        check()?;
        let metadata = opened.metadata()?;
        require(metadata.is_dir(), "read_observation_directory")?;
        // The FD is the one just traversed by the reader, not a path recapture.
        record(path, Some(Stamp::of(&metadata)), None, None, true)
    })();
    if let Err(error) = &result {
        failed(error);
    }
    result
}
pub(crate) fn selected_file(
    path: &Path,
    opened: &File,
    before: &Metadata,
    bytes: &[u8],
) -> Result<()> {
    file(path, opened, before, bytes)?;
    if active() {
        record(path, Some(Stamp::of(before)), Some(bytes), None, true)?;
    }
    Ok(())
}
pub(crate) fn file(path: &Path, file: &File, before: &Metadata, bytes: &[u8]) -> Result<()> {
    if !active() {
        return Ok(());
    }
    let result = (|| {
        check()?;
        let stamp = Stamp::of(before);
        require(
            before.is_file()
                && Stamp::of(&file.metadata()?) == stamp
                && Stamp::of(&fs::symlink_metadata(path)?) == stamp
                && bytes.len() as u64 == before.len(),
            "read_observation_file_changed",
        )?;
        record(path, Some(stamp), Some(bytes), None, false)
    })();
    if let Err(error) = &result {
        failed(error);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn capture() -> Capture {
        Capture::begin(
            Instant::now() + std::time::Duration::from_secs(3),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap()
    }
    fn populated(root: &Path) -> (Capture, PathBuf) {
        let file = root.join("body");
        fs::write(&file, b"body").unwrap();
        let capture = capture();
        assert_eq!(super::super::read_regular(&file, 4).unwrap(), b"body");
        (capture, file)
    }

    #[test]
    fn selected_observation_refuses_same_leaf_ancestor_symlink_substitution() {
        for ancestor in [true, false] {
            let fixture = tempfile::tempdir().unwrap();
            let parent = fixture.path().join("ancestor");
            let root = parent.join("source");
            fs::create_dir_all(root.join("nested")).unwrap();
            let leaf = root.join("nested/body");
            fs::write(&leaf, b"identical").unwrap();
            let before = fs::metadata(&leaf).unwrap();
            let capture = capture();
            crate::context_packets::read_selected(root.to_str().unwrap(), "nested/body", 16)
                .unwrap();
            let observation = capture.finish().unwrap();
            let old = if ancestor {
                parent
            } else {
                root.join("nested")
            };
            let moved = old.with_file_name("moved-original");
            fs::rename(&old, &moved).unwrap();
            symlink(&moved, &old).unwrap();
            let after = fs::metadata(&leaf).unwrap();
            assert_eq!((before.dev(), before.ino()), (after.dev(), after.ino()));
            assert_eq!(fs::read(&leaf).unwrap(), b"identical");
            assert!(
                crate::context_packets::read_selected(root.to_str().unwrap(), "nested/body", 16)
                    .is_err()
            );
            assert!(
                observation.check().is_err(),
                "same leaf and bytes do not authenticate the original nofollow route"
            );
        }
    }

    #[test]
    fn selected_observation_pins_opened_directories_not_later_path_replacements() {
        let fixture = tempfile::tempdir().unwrap();
        let original = fixture.path().join("original");
        fs::create_dir(&original).unwrap();
        let opened = File::open(&original).unwrap();
        let before = Stamp::of(&opened.metadata().unwrap());
        fs::rename(&original, fixture.path().join("retired")).unwrap();
        fs::create_dir(&original).unwrap();
        let capture = capture();
        directory(&original, &opened).unwrap();
        let observed = capture.reads.borrow();
        assert!(observed.entries[&original].stamp.as_ref() == Some(&before));
        assert!(
            observed.entries[&original].stamp.as_ref()
                != Some(&Stamp::of(&fs::metadata(&original).unwrap()))
        );
        drop(observed);
        drop(capture);
    }

    #[test]
    fn selected_observation_ignores_unrelated_parent_activity_but_checks_privacy() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("selected");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("body"), b"body").unwrap();
        let capture = capture();
        crate::context_packets::read_selected(root.to_str().unwrap(), "body", 4).unwrap();
        let observation = capture.finish().unwrap();
        fs::create_dir(fixture.path().join("other-workspace")).unwrap();
        fs::write(
            fixture.path().join("other-workspace/unrelated"),
            b"activity",
        )
        .unwrap();
        observation.check().unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o750)).unwrap();
        assert!(observation.check().is_err());
    }

    #[test]
    fn ordinary_observation_preserves_retained_hardlinks_and_reader_traversal_semantics() {
        let fixture = tempfile::tempdir().unwrap();
        let real = fixture.path().join("real");
        fs::create_dir(&real).unwrap();
        let file = real.join("body");
        fs::write(&file, b"body").unwrap();
        fs::hard_link(&file, real.join("retained")).unwrap();
        symlink(&real, fixture.path().join("alias")).unwrap();
        let path = fixture.path().join("alias/body");
        assert_eq!(super::super::read_regular(&path, 4).unwrap(), b"body");
        let capture = capture();
        super::super::read_regular(&path, 4).unwrap();
        let observation = capture.finish().unwrap();
        assert_eq!(observation.entries[&path].stamp.as_ref().unwrap().links, 2);
        observation.check().unwrap();
    }

    #[test]
    fn populated_nested_captures_enforce_four_without_losing_outer_observations() {
        let fixture = tempfile::tempdir().unwrap();
        let (outer, file) = populated(fixture.path());
        let mut captures = vec![outer, capture(), capture(), capture()];
        super::super::read_regular(&file, 4).unwrap();
        assert_eq!(
            Capture::begin(
                Instant::now() + std::time::Duration::from_secs(3),
                Arc::new(AtomicBool::new(false))
            )
            .err()
            .unwrap()
            .code(),
            "read_observation_nesting"
        );
        while let Some(capture) = captures.pop() {
            let observation = capture.finish().unwrap();
            assert_eq!(observation.file_bytes(&file).unwrap(), b"body");
            observation.check().unwrap();
        }
        assert!(!active());
    }

    #[test]
    fn populated_capture_drop_unwind_and_failed_finish_leave_no_scope_leaks() {
        let fixture = tempfile::tempdir().unwrap();
        let (outer, file) = populated(fixture.path());
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _inner = capture();
                super::super::read_regular(&file, 4).unwrap();
                panic!("controlled populated capture unwind");
            }))
            .is_err()
        );
        assert!(active());
        outer.finish().unwrap().check().unwrap();
        assert!(!active());

        let (outer, _) = populated(fixture.path());
        let inner = capture();
        super::super::read_regular(&file, 4).unwrap();
        assert_eq!(
            outer.finish().err().unwrap().code(),
            "read_observation_scope"
        );
        inner.finish().unwrap().check().unwrap();
        assert!(!active());

        let (capture, _) = populated(fixture.path());
        capture.reads.borrow().stop.store(true, Ordering::Release);
        assert_eq!(
            capture.finish().err().unwrap().code(),
            "read_observation_deadline"
        );
        assert!(!active());
    }

    #[test]
    fn populated_capture_path_and_byte_limits_are_sticky_and_keep_old_pins() {
        let fixture = tempfile::tempdir().unwrap();
        let (outer, file) = populated(fixture.path());
        let inner = capture();
        super::super::read_regular(&file, 4).unwrap();
        for i in 1..MAX_PATHS {
            absent(&fixture.path().join(format!("absent-{i}"))).unwrap();
        }
        super::super::read_regular(&file, 4).unwrap(); // Identical path is not another charge.
        assert!(absent(&fixture.path().join("overflow")).is_err());
        assert_eq!(outer.reads.borrow().file_bytes(&file).unwrap(), b"body");
        assert_eq!(inner.reads.borrow().entries.len(), MAX_PATHS);
        assert!(inner.finish().is_err());
        assert!(outer.finish().is_err());
        assert!(!active());

        let (capture, file) = populated(fixture.path());
        // Counter-boundary unit setup avoids allocating 256 MiB of test data.
        // Real consumed bytes/pins remain populated and must not be discarded.
        capture.reads.borrow_mut().bytes = MAX_BYTES - 4;
        let next = fixture.path().join("next");
        fs::write(&next, b"next").unwrap();
        super::super::read_regular(&next, 4).unwrap();
        assert_eq!(capture.reads.borrow().bytes, MAX_BYTES);
        let extra = fixture.path().join("extra");
        fs::write(&extra, b"x").unwrap();
        assert!(super::super::read_regular(&extra, 1).is_err());
        assert_eq!(capture.reads.borrow().file_bytes(&file).unwrap(), b"body");
        assert_eq!(capture.reads.borrow().bytes, MAX_BYTES);
        assert!(capture.finish().is_err());
        assert!(!active());
    }

    #[test]
    fn conflicting_consumed_observation_cannot_be_replaced_or_finished_after_restore() {
        let fixture = tempfile::tempdir().unwrap();
        let (capture, file) = populated(fixture.path());
        fs::write(&file, b"evil").unwrap();
        assert!(super::super::read_regular(&file, 4).is_err());
        assert_eq!(capture.reads.borrow().file_bytes(&file).unwrap(), b"body");
        fs::write(&file, b"body").unwrap();
        assert!(capture.finish().is_err());
        assert!(!active());
    }

    #[test]
    fn populated_capture_deduplicates_only_identical_authority_pins_per_scope() {
        let fixture = tempfile::tempdir().unwrap();
        let (outer, file) = populated(fixture.path());
        let inner = capture();
        super::super::read_regular(&file, 4).unwrap();
        let pins = (0..MAX_AUTHORITIES)
            .map(|_| Rc::new(Cell::new(true)))
            .collect::<Vec<_>>();
        for pin in &pins {
            authority(pin.clone()).unwrap();
        }
        for _ in 0..256 {
            authority(pins[0].clone()).unwrap();
        }
        assert_eq!(outer.reads.borrow().authorities.len(), MAX_AUTHORITIES);
        assert_eq!(inner.reads.borrow().authorities.len(), MAX_AUTHORITIES);
        assert!(authority(Rc::new(Cell::new(true))).is_err());
        assert!(inner.finish().is_err());
        assert!(outer.finish().is_err());
        assert!(!active());
    }

    #[test]
    fn populated_capture_and_retained_observation_refuse_retired_read_authority() {
        let fixture = tempfile::tempdir().unwrap();
        let (capture, _) = populated(fixture.path());
        let pin = Rc::new(Cell::new(true));
        authority(pin.clone()).unwrap();
        let observation = capture.finish().unwrap();
        pin.set(false);
        assert_eq!(
            observation.check().err().unwrap().code(),
            "read_observation_authority_retired"
        );
        pin.set(true);
        assert!(
            observation.check().is_err(),
            "an observed retired pin cannot revive this observation"
        );

        let (capture, _) = populated(fixture.path());
        pin.set(false);
        assert!(authority(pin.clone()).is_err());
        assert!(capture.finish().is_err());
        assert!(!active());

        let (outer, file) = populated(fixture.path());
        let inner = super::tests::capture();
        super::super::read_regular(&file, 4).unwrap();
        pin.set(true);
        authority(pin.clone()).unwrap();
        pin.set(false);
        assert!(inner.finish().is_err());
        pin.set(true);
        assert!(
            outer.finish().is_err(),
            "failed inner finish must not hide retirement from the populated outer scope"
        );
        assert!(!active());
    }
}
pub(crate) fn namespace(path: &Path, names: Option<&[OsString]>) -> Result<()> {
    if !active() {
        return Ok(());
    }
    let result = (|| {
        let stamp = match fs::symlink_metadata(path) {
            Ok(m) => {
                require(
                    m.is_dir() && !m.file_type().is_symlink(),
                    "read_observation_directory",
                )?;
                Some(Stamp::of(&m))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        record(path, stamp, None, names, false)
    })();
    if let Err(error) = &result {
        failed(error);
    }
    result
}
impl Observation {
    fn remember(&self, error: &crate::Error) {
        if self.failed.get().is_none() {
            self.failed.set(Some(error.code()));
        }
    }
    pub(crate) fn was_absent(&self, path: &Path) -> bool {
        self.entries
            .get(path)
            .is_some_and(|entry| entry.stamp.is_none())
    }
    fn budget(&self) -> Result<()> {
        if let Some(code) = self.failed.get() {
            return Err(crate::Error(code));
        }
        let result = require(
            self.authorities.iter().all(|pin| pin.get()),
            "read_observation_authority_retired",
        )
        .and_then(|()| {
            require(
                !self.stop.load(Ordering::Acquire) && Instant::now() < self.deadline,
                "read_observation_deadline",
            )
        });
        if let Err(error) = &result {
            self.remember(error);
        }
        result
    }
    fn open_anchored(&self, path: &Path) -> Result<File> {
        let mut parts = path.components();
        require(
            parts.next() == Some(Component::RootDir),
            "read_observation_anchor",
        )?;
        self.budget()?;
        let mut opened = File::open("/")?;
        let mut prefix = PathBuf::from("/");
        let validate = |file: &File, prefix: &Path| -> Result<()> {
            self.budget()?;
            let pin = self
                .entries
                .get(prefix)
                .ok_or(crate::Error("read_observation_anchor_missing"))?;
            require(
                pin.anchored && Some(Stamp::of(&file.metadata()?)) == pin.stamp,
                "read_observation_anchor_changed",
            )?;
            self.budget()
        };
        validate(&opened, &prefix)?;
        for component in parts {
            let Component::Normal(name) = component else {
                return Err(crate::Error("read_observation_anchor"));
            };
            let parent = prefix.clone();
            prefix.push(name);
            let pin = self
                .entries
                .get(&prefix)
                .and_then(|entry| entry.stamp.as_ref())
                .ok_or(crate::Error("read_observation_anchor_missing"))?;
            let name = CString::new(name.as_encoded_bytes())
                .map_err(|_| crate::Error("read_observation_anchor"))?;
            self.budget()?;
            let fd = unsafe {
                libc::openat(
                    opened.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC
                        | libc::O_NONBLOCK
                        | if pin.directory { libc::O_DIRECTORY } else { 0 },
                )
            };
            require(fd >= 0, "read_observation_anchor_changed")?;
            let next = unsafe { File::from_raw_fd(fd) };
            validate(&opened, &parent)?;
            validate(&next, &prefix)?;
            opened = next;
        }
        Ok(opened)
    }
    /// Callback-free. Never parses/reloads history, invokes inventory or adopts
    /// newly visible bytes. Equality is against the bytes actually consumed.
    pub(crate) fn check(&self) -> Result<()> {
        let result = (|| {
            for (path, entry) in &self.entries {
                self.budget()?;
                let anchored = if entry.anchored {
                    Some(self.open_anchored(path)?)
                } else {
                    None
                };
                let current = match anchored
                    .as_ref()
                    .map_or_else(|| fs::symlink_metadata(path), File::metadata)
                {
                    Ok(m) => Some(Stamp::of(&m)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(e) => return Err(e.into()),
                };
                require(current == entry.stamp, "read_observation_changed")?;
                self.budget()?;
                if let Some(expected) = &entry.bytes {
                    let mut file = match anchored {
                        Some(file) => file,
                        None => crate::platform::open_readonly(path)?,
                    };
                    self.budget()?;
                    require(
                        Some(Stamp::of(&file.metadata()?)) == entry.stamp,
                        "read_observation_changed",
                    )?;
                    self.budget()?;
                    let mut actual = Vec::with_capacity(expected.len());
                    (&mut file)
                        .take(expected.len() as u64 + 1)
                        .read_to_end(&mut actual)?;
                    self.budget()?;
                    require(
                        actual == *expected && Some(Stamp::of(&file.metadata()?)) == entry.stamp,
                        "read_observation_changed",
                    )?;
                }
                if let Some(expected) = &entry.names {
                    let mut names = fs::read_dir(path)?
                        .take(2049)
                        .map(|e| e.map(|e| e.file_name()))
                        .collect::<std::io::Result<Vec<_>>>()?;
                    names.sort();
                    require(names == *expected, "read_observation_namespace_changed")?;
                }
                // Re-traverse from the root after reading too: a moved original
                // directory reached via a new symlink is not the original route.
                let after = if entry.anchored {
                    self.open_anchored(path)?.metadata().map(|m| Stamp::of(&m))
                } else {
                    fs::symlink_metadata(path).map(|m| Stamp::of(&m))
                };
                require(
                    match after {
                        Ok(stamp) => Some(stamp) == entry.stamp,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => entry.stamp.is_none(),
                        Err(_) => false,
                    },
                    "read_observation_changed",
                )?;
            }
            self.budget()
        })();
        if let Err(error) = &result {
            self.remember(error);
        }
        result
    }
    pub(crate) fn file_binding(&self, path: &Path) -> Result<(String, u64, u64)> {
        let entry = self
            .entries
            .get(path)
            .ok_or(crate::Error("read_observation_missing_input"))?;
        let stamp = entry
            .stamp
            .as_ref()
            .ok_or(crate::Error("read_observation_missing_input"))?;
        let bytes = entry
            .bytes
            .as_ref()
            .ok_or(crate::Error("read_observation_missing_input"))?;
        Ok((
            crate::native_delivery::raw_sha256(bytes),
            stamp.device,
            stamp.inode,
        ))
    }
    #[cfg(test)]
    pub(crate) fn file_bytes(&self, path: &Path) -> Result<&[u8]> {
        self.entries
            .get(path)
            .and_then(|e| e.bytes.as_deref())
            .ok_or(crate::Error("read_observation_missing_input"))
    }
}
