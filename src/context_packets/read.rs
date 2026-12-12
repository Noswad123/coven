//! Generic selected-source traversal is local: existing safe readers are tied to
//! managed authority leaves or only protect the final component, not arbitrary roots.
use super::*;

#[derive(Debug, PartialEq)]
pub(crate) struct SelectedFile {
    pub bytes: Vec<u8>,
    pub root_identity: Value,
    pub file_identity: Value,
    // Includes timestamps for consistency only; never serialized into context.
    stamp: Vec<i128>,
}

#[cfg(unix)]
pub(crate) fn selected(root: &str, relative: &str, limit: usize) -> Result<SelectedFile> {
    use std::ffi::CString;
    use std::fs::File;
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::MetadataExt;

    path(relative)?;
    path(
        root.strip_prefix('/')
            .ok_or(crate::Error("context_packets_path"))?,
    )?;
    fn open(parent: &File, name: &str, directory: bool) -> Result<File> {
        let name = CString::new(name).map_err(|_| crate::Error("context_packets_path"))?;
        // Every supplied component has been checked, including root ancestors.
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY
                    | libc::O_NOFOLLOW
                    | libc::O_CLOEXEC
                    | libc::O_NONBLOCK
                    | if directory { libc::O_DIRECTORY } else { 0 },
            )
        };
        require(fd >= 0, "context_packets_source_unavailable_or_link")?;
        Ok(unsafe { File::from_raw_fd(fd) })
    }
    fn identity(m: &std::fs::Metadata) -> Value {
        json!({"device":m.dev().to_string(),"inode":m.ino().to_string()})
    }
    fn stamp(m: &std::fs::Metadata) -> Vec<i128> {
        vec![
            m.dev() as i128,
            m.ino() as i128,
            m.len() as i128,
            m.nlink() as i128,
            m.mtime() as i128,
            m.mtime_nsec() as i128,
            m.ctime() as i128,
            m.ctime_nsec() as i128,
        ]
    }
    let mut dir = File::open("/")?;
    let observing = crate::read_fs::observed::active();
    let mut traversed = observing.then(|| std::path::PathBuf::from("/"));
    if let Some(path) = &traversed {
        crate::read_fs::observed::directory(path, &dir)?;
    }
    for component in root[1..].split('/') {
        dir = open(&dir, component, true)?;
        if let Some(path) = &mut traversed {
            path.push(component);
            crate::read_fs::observed::directory(path, &dir)?;
        }
    }
    let root_metadata = dir.metadata()?;
    let root_identity = identity(&root_metadata);
    let parts: Vec<_> = relative.split('/').collect();
    for component in &parts[..parts.len() - 1] {
        dir = open(&dir, component, true)?;
        if let Some(path) = &mut traversed {
            path.push(component);
            crate::read_fs::observed::directory(path, &dir)?;
        }
    }
    let mut file = open(&dir, parts[parts.len() - 1], false)?;
    let before = file.metadata()?;
    require(
        before.is_file() && before.nlink() == 1,
        "context_packets_nonregular_or_hardlink",
    )?;
    require(before.len() <= limit as u64, "context_packets_file_limit")?;
    let mut bytes = Vec::new();
    (&mut file).take(limit as u64 + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    require(
        bytes.len() <= limit
            && bytes.len() as u64 == before.len()
            && stamp(&before) == stamp(&after),
        "context_packets_read_changed_or_limit",
    )?;
    crate::read_fs::observed::selected_file(
        &std::path::Path::new(root).join(relative),
        &file,
        &before,
        &bytes,
    )?;
    Ok(SelectedFile {
        bytes,
        root_identity,
        file_identity: identity(&before),
        stamp: stamp(&before),
    })
}

#[cfg(not(unix))]
pub(crate) fn selected(_: &str, _: &str, _: usize) -> Result<SelectedFile> {
    Err(crate::Error("context_packets_platform_unsupported"))
}
