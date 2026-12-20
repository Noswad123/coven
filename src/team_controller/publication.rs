//! Private Linux anonymous-frame publication. A descriptor is never recovered
//! from a PID/path/hash; only the live creator can link its zero-link inode.
use super::*;
use crate::storage::{EvidenceIo, SystemEvidenceIo};
use std::{fs::File, os::unix::fs::MetadataExt, path::Path};

pub(super) trait OwnershipLogIo: EvidenceIo {
    #[cfg(all(test, target_os = "linux"))]
    fn ownership_intent_verified(&self) -> Result<()> {
        Ok(())
    }
    fn sync_ownership_log(&self, file: &File) -> std::io::Result<()> {
        self.sync_file(file)
    }
}
impl OwnershipLogIo for SystemEvidenceIo {
    fn sync_ownership_log(&self, file: &File) -> std::io::Result<()> {
        #[cfg(test)]
        {
            experiment()
                .map_err(|e| std::io::Error::other(e.code()))?
                .primitive
                .sync(file)
        }
        #[cfg(not(test))]
        self.sync_file(file)
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(super) enum Primitive {
    All,
    Data,
}
#[cfg(test)]
impl Primitive {
    pub(super) fn sync(self, file: &File) -> std::io::Result<()> {
        match self {
            Self::All => SystemEvidenceIo.sync_file(file),
            Self::Data => file.sync_data(),
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Data => "data",
        }
    }
}
#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) struct Experiment {
    pub primitive: Primitive,
    pub timing: bool,
}
#[cfg(test)]
impl Experiment {
    fn parse(selector: Option<&std::ffi::OsStr>, timing: bool) -> Result<Self> {
        let primitive = match selector {
            None => Primitive::All,
            Some(v) if v == "all" => Primitive::All,
            Some(v) if v == "data" => Primitive::Data,
            _ => return Err(crate::Error("team_controller_log_sync_experiment")),
        };
        Ok(Self { primitive, timing })
    }
    pub(super) fn forward(self, command: &mut std::process::Command) {
        command.env("COVEN_T_OWNERSHIP_LOG_SYNC", self.primitive.name());
        if self.timing {
            command.env("COVEN_T_PHASE_TIMING", "1");
        }
    }
}
#[cfg(test)]
pub(super) fn experiment() -> Result<Experiment> {
    static SELECTED: std::sync::OnceLock<Result<Experiment>> = std::sync::OnceLock::new();
    SELECTED
        .get_or_init(|| {
            Experiment::parse(
                std::env::var_os("COVEN_T_OWNERSHIP_LOG_SYNC").as_deref(),
                std::env::var_os("COVEN_T_PHASE_TIMING").as_deref()
                    == Some(std::ffi::OsStr::new("1")),
            )
        })
        .as_ref()
        .copied()
        .map_err(|e| crate::Error(e.code()))
}

macro_rules! barrier {
    ($revision:expr, $label:literal, $operation:expr) => {{
        #[cfg(test)]
        let at = std::time::Instant::now();
        let result = $operation;
        #[cfg(test)]
        if $crate::team_controller::publication::experiment().is_ok_and(|e| e.timing) {
            let elapsed_us = at.elapsed().as_micros();
            let before = at.elapsed().as_nanos();
            let mut clock = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            let valid = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut clock) } == 0
                && clock.tv_sec >= 0 && clock.tv_nsec >= 0;
            let after = at.elapsed().as_nanos();
            let monotonic_ns = if valid { clock.tv_sec as u128 * 1_000_000_000 + clock.tv_nsec as u128 } else { 0 };
            #[cfg(target_os = "linux")]
            let tid = unsafe { libc::syscall(libc::SYS_gettid) };
            #[cfg(not(target_os = "linux"))]
            let tid: libc::c_long = 0;
            let record = format!(
                "T_BARRIER test={} revision={} kind={} elapsed_us={} pid={} tid={} monotonic_ns={} clock_valid={} clock_lo_ns={} clock_hi_ns={}\n",
                std::thread::current().name().unwrap_or("unnamed"),
                $revision,
                $label,
                elapsed_us,
                std::process::id(),
                tid,
                monotonic_ns,
                valid,
                before,
                after
            );
            std::io::Write::write_all(&mut std::io::stderr().lock(), record.as_bytes())
                .expect("barrier diagnostic output");
        }
        result
    }};
}
pub(super) use barrier;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Point {
    Anonymous,
    Link,
    Linked,
    Replace,
    Replaced,
    Cleanup,
}
pub(super) fn point(_point: Point) -> std::io::Result<()> {
    #[cfg(test)]
    tests::point(_point)?;
    Ok(())
}

pub(super) fn private_owner_mode(uid: u32, mode: u32) -> bool {
    // SAFETY: geteuid has no arguments or memory effects.
    uid == unsafe { libc::geteuid() } && mode & 0o7777 == 0o600
}
pub(super) fn private_file(file: &File) -> Result<()> {
    let m = file.metadata()?;
    require(
        m.is_file() && private_owner_mode(m.uid(), m.mode()),
        "team_controller_identity",
    )
}

pub(super) fn anonymous(dir: &Path) -> Result<File> {
    point(Point::Anonymous)?;
    #[cfg(target_os = "linux")]
    {
        use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_TMPFILE | libc::O_CLOEXEC)
            .open(dir)
            .map_err(|_| crate::Error("team_controller_publication_unsupported"))?;
        let m = file.metadata()?;
        private_file(&file)?;
        require(
            m.is_file() && m.nlink() == 0 && m.len() == 0 && m.dev() == dir.metadata()?.dev(),
            "team_controller_identity",
        )?;
        let proc = std::fs::metadata(format!("/proc/self/fd/{}", file.as_raw_fd()))
            .map_err(|_| crate::Error("team_controller_publication_unsupported"))?;
        require(
            proc.dev() == m.dev() && proc.ino() == m.ino(),
            "team_controller_identity",
        )?;
        Ok(file)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = dir;
        Err(crate::Error("team_controller_publication_unsupported"))
    }
}

pub(super) fn link(file: &File, target: &Path) -> Result<()> {
    let link_error = |error: std::io::Error| {
        if matches!(
            error.raw_os_error(),
            Some(
                libc::ENOSYS
                    | libc::EOPNOTSUPP
                    | libc::EXDEV
                    | libc::EPERM
                    | libc::EACCES
                    | libc::ENOENT
            )
        ) {
            crate::Error("team_controller_publication_unsupported")
        } else {
            error.into()
        }
    };
    point(Point::Link).map_err(link_error)?;
    private_file(file)?;
    require(file.metadata()?.nlink() == 0, "team_controller_identity")?;
    #[cfg(target_os = "linux")]
    {
        use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
        let source = std::ffi::CString::new(format!("/proc/self/fd/{}", file.as_raw_fd()))
            .map_err(|_| crate::Error("team_controller_identity"))?;
        let target = std::ffi::CString::new(target.as_os_str().as_bytes())
            .map_err(|_| crate::Error("team_controller_identity"))?;
        // SAFETY: both C strings live through the syscall. SYMLINK_FOLLOW applies
        // only to our live owned fd, not a caller-selected source path. No replace.
        if unsafe {
            libc::linkat(
                libc::AT_FDCWD,
                source.as_ptr(),
                libc::AT_FDCWD,
                target.as_ptr(),
                libc::AT_SYMLINK_FOLLOW,
            )
        } != 0
        {
            return Err(link_error(std::io::Error::last_os_error()));
        }
    }
    #[cfg(not(target_os = "linux"))]
    return Err(crate::Error("team_controller_publication_unsupported"));
    point(Point::Linked)?;
    Ok(())
}

pub(super) fn replace(
    path: &Path,
    bytes: &[u8],
    _revision: u64,
    unit: &super::budget::ControlUnit,
    io: &impl EvidenceIo,
) -> Result<()> {
    unit.check()?;
    let parent = path
        .parent()
        .ok_or(crate::Error("team_controller_inventory"))?;
    let mut temp = io.temporary(parent)?;
    let prepared = (|| -> Result<()> {
        unit.check()?;
        io.write(temp.as_file_mut(), bytes)?;
        unit.check()?;
        barrier!(_revision, "inventory_file", io.sync_file(temp.as_file()))?;
        unit.check()?;
        point(Point::Replace)?;
        Ok(())
    })();
    if let Err(error) = prepared {
        // Only this newly created inventory replacement temp is ever cleaned.
        let _ = io.cleanup(temp);
        return Err(error);
    }
    temp.persist(path).map_err(|e| e.error)?;
    point(Point::Replaced)?;
    unit.check()?;
    barrier!(_revision, "inventory_dir", io.sync_dir(parent))?;
    unit.check()?;
    point(Point::Cleanup)?;
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::{Experiment, Point, Primitive};
    use std::{cell::RefCell, rc::Rc};
    type Hook = Rc<dyn Fn(Point) -> std::io::Result<()>>;
    thread_local! { static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) }; }
    pub(crate) struct Scope(Option<Hook>);
    pub(crate) fn scope(hook: impl Fn(Point) -> std::io::Result<()> + 'static) -> Scope {
        Scope(HOOK.replace(Some(Rc::new(hook))))
    }
    impl Drop for Scope {
        fn drop(&mut self) {
            HOOK.replace(self.0.take());
        }
    }
    pub(super) fn point(point: Point) -> std::io::Result<()> {
        let hook = HOOK.with_borrow(Clone::clone);
        hook.map_or(Ok(()), |h| h(point))
    }
    #[test]
    fn experiment_selector_is_closed_without_environment_mutation() {
        use std::ffi::OsStr;
        assert!(matches!(
            Experiment::parse(None, false).unwrap().primitive,
            Primitive::All
        ));
        assert!(matches!(
            Experiment::parse(Some(OsStr::new("all")), true)
                .unwrap()
                .primitive,
            Primitive::All
        ));
        assert!(matches!(
            Experiment::parse(Some(OsStr::new("data")), true)
                .unwrap()
                .primitive,
            Primitive::Data
        ));
        for invalid in ["", "ALL", "baseline", "sync_data"] {
            assert!(Experiment::parse(Some(OsStr::new(invalid)), false).is_err());
        }
        use std::os::unix::ffi::OsStrExt;
        assert!(Experiment::parse(Some(OsStr::from_bytes(&[0xff])), false).is_err());
    }
}
