use crate::{Error, Result, error::require, platform};
use std::{
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};
#[cfg(unix)]
#[path = "read_observation.rs"]
pub(crate) mod observed;

pub(crate) fn read_regular(path: &Path, limit: usize) -> Result<Vec<u8>> {
    #[cfg(unix)]
    observed::check()?;
    platform::ensure_supported()?;
    let mut input = match platform::open_readonly(path) {
        Ok(input) => input,
        Err(error) => {
            #[cfg(unix)]
            if observed::active() {
                #[cfg(test)]
                tests::absence_probe();
                if fs::symlink_metadata(path)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                {
                    observed::absent(path)?;
                }
            }
            return Err(error);
        }
    };
    #[cfg(unix)]
    observed::check()?;
    let before = input.metadata()?;
    #[cfg(unix)]
    observed::check()?;
    require(before.is_file(), "handoff_file_unavailable")?;
    let mut bytes = Vec::new();
    input
        .by_ref()
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)?;
    require(bytes.len() <= limit, "handoff_size_limit")?;
    #[cfg(unix)]
    observed::file(path, &input, &before, &bytes)?;
    Ok(bytes)
}

pub(crate) fn managed(root: &Path, relative: &Path, directory: bool) -> Result<PathBuf> {
    let mut selected = root.to_owned();
    let parts = relative.components().collect::<Vec<_>>();
    require(!parts.is_empty(), "unsafe_archive_path")?;
    for (index, part) in parts.iter().enumerate() {
        let Component::Normal(name) = part else {
            return Err(Error("unsafe_archive_path"));
        };
        selected.push(name);
        let metadata = match fs::symlink_metadata(&selected) {
            Ok(value) => value,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        require(
            if directory || index + 1 < parts.len() {
                metadata.is_dir()
            } else {
                metadata.is_file()
            },
            "unsafe_archive_path",
        )?;
        #[cfg(unix)]
        if metadata.is_dir() {
            observed::metadata(&selected, &metadata)?;
        }
    }
    Ok(selected)
}

pub(crate) fn workspace(path: &Path) -> Result<PathBuf> {
    platform::ensure_supported()?;
    let root = path.canonicalize()?;
    require(root.is_dir(), "invalid_handoff_workspace")?;
    let marker = managed(&root, Path::new("coven.json"), false)?;
    require(marker.is_file(), "invalid_handoff_workspace")?;
    Ok(root)
}

pub(crate) fn path_text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or(Error("non_unicode_path_unsupported"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        sync::{Arc, atomic::AtomicBool},
        time::{Duration, Instant},
    };

    thread_local! {static ABSENCE_PROBES: Cell<usize> = const {Cell::new(0)};}
    pub(super) fn absence_probe() {
        ABSENCE_PROBES.with(|count| count.set(count.get() + 1));
    }

    #[test]
    fn inactive_failed_read_preserves_error_without_absence_observation_work() {
        assert!(!observed::active());
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing");
        let expected = platform::open_readonly(&missing).err().unwrap();
        ABSENCE_PROBES.with(|count| count.set(0));
        for _ in 0..2050 {
            assert_eq!(read_regular(&missing, 1).err().unwrap(), expected);
        }
        assert_eq!(ABSENCE_PROBES.with(Cell::get), 0);
        assert!(!observed::active());

        let capture = observed::Capture::begin(
            Instant::now() + Duration::from_secs(3),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        assert_eq!(read_regular(&missing, 1).err().unwrap(), expected);
        assert_eq!(ABSENCE_PROBES.with(Cell::get), 1);
        assert!(capture.finish().unwrap().was_absent(&missing));
    }
}
