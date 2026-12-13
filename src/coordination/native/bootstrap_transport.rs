//! Private one-use selected-FD handoff on the existing owned control socket.
//! No reserved FD additions; controlled selections cannot become received callers.
use super::authority_domain::DomainCapability;
use crate::{Result, error::require, native_delivery::wire::Workspace};
use std::{
    fs::File,
    os::unix::{
        io::{AsRawFd, FromRawFd},
        net::UnixStream,
    },
    path::Path,
};

/// Inert transport custody only. No issuer/member/caller conversion exists here.
pub(crate) struct PendingSelection {
    root: std::path::PathBuf,
    workspace: Workspace,
    authority: String,
    selector: File,
    root_fd: File,
    binding_sha256: [u8; 32],
}
impl PendingSelection {
    pub(crate) fn validate_context(
        &self,
        root: &Path,
        workspace: &Workspace,
        authority: &str,
        parent: &crate::native_profile::FileIdentity,
        binding_sha256: &[u8; 32],
    ) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        require(
            self.binding_sha256 == *binding_sha256,
            "selected_bootstrap_binding",
        )?;
        require(
            self.root == root && &self.workspace == workspace && self.authority == authority,
            "selected_bootstrap_scope",
        )?;
        let fd = self.root_fd.metadata()?;
        let actual = std::fs::symlink_metadata(root.join("state"))?;
        require(
            fd.is_dir()
                && actual.is_dir()
                && fd.dev().to_string() == parent.device
                && fd.ino().to_string() == parent.inode
                && fd.dev() == actual.dev()
                && fd.ino() == actual.ino(),
            "selected_bootstrap_root",
        )
    }
    pub(in crate::coordination::native) fn into_parts(
        self,
    ) -> (std::path::PathBuf, Workspace, String, File) {
        (self.root, self.workspace, self.authority, self.selector)
    }
}
pub(crate) fn send(
    stream: &UnixStream,
    domain: &DomainCapability,
    binding: &[u8],
    unit: &crate::team_controller::ControlUnit,
) -> Result<()> {
    use sha2::{Digest, Sha256};
    let file = domain.immutable_transfer()?;
    let mut packet = [0u8; 33];
    packet[0] = b'K';
    packet[1..].copy_from_slice(&Sha256::digest(binding));
    let mut control = [0usize; 8];
    let mut iov = libc::iovec {
        iov_base: packet.as_mut_ptr().cast(),
        iov_len: packet.len(),
    };
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = unsafe { libc::CMSG_SPACE(std::mem::size_of::<i32>() as _) } as usize;
    unsafe {
        let c = libc::CMSG_FIRSTHDR(&message);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<i32>() as _) as usize;
        std::ptr::write_unaligned(libc::CMSG_DATA(c).cast::<i32>(), file.as_raw_fd());
    }
    loop {
        unit.check()?;
        let count = unsafe {
            libc::sendmsg(
                stream.as_raw_fd(),
                &message,
                libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT,
            )
        };
        if count == packet.len() as isize {
            return Ok(());
        }
        if count >= 0 {
            return Err(crate::Error("selected_bootstrap_partial"));
        }
        let error = std::io::Error::last_os_error();
        if matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
        ) {
            unit.pause()?;
        } else {
            return Err(error.into());
        }
    }
}
/// Called only by the owned test-process bootstrap over inherited control198.
/// Slot190 pins the K parent (`state`), not a newly allocated bootstrap slot.
pub(crate) fn receive(
    stream: &UnixStream,
    root: &Path,
    workspace: Workspace,
    authority: &str,
    root_fd: &File,
    unit: &crate::team_controller::ControlUnit,
) -> Result<PendingSelection> {
    use std::os::unix::fs::MetadataExt;
    let actual = std::fs::symlink_metadata(root.join("state"))?;
    let selected = root_fd.metadata()?;
    require(
        actual.is_dir()
            && selected.is_dir()
            && actual.dev() == selected.dev()
            && actual.ino() == selected.ino(),
        "selected_bootstrap_root",
    )?;
    let mut packet = [0u8; 33];
    let mut control = [0usize; 8];
    let mut offset = 0;
    let mut files = Vec::new();
    while offset < packet.len() {
        unit.check()?;
        let mut iov = libc::iovec {
            iov_base: packet[offset..].as_mut_ptr().cast(),
            iov_len: packet.len() - offset,
        };
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &mut iov;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = std::mem::size_of_val(&control);
        let count = unsafe {
            libc::recvmsg(
                stream.as_raw_fd(),
                &mut message,
                libc::MSG_CMSG_CLOEXEC | libc::MSG_DONTWAIT,
            )
        };
        if count < 0 {
            let error = std::io::Error::last_os_error();
            if matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
            ) {
                unit.pause()?;
                continue;
            }
            return Err(error.into());
        }
        // Own every delivered descriptor before rejecting malformed ancillary data.
        let mut invalid = false;
        unsafe {
            let mut c = libc::CMSG_FIRSTHDR(&message);
            while !c.is_null() {
                let header = libc::CMSG_LEN(0) as usize;
                require((*c).cmsg_len >= header, "selected_bootstrap_ancillary")?;
                if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                    let n = ((*c).cmsg_len - header) / std::mem::size_of::<i32>();
                    for i in 0..n {
                        files.push(File::from_raw_fd(std::ptr::read_unaligned(
                            libc::CMSG_DATA(c).cast::<i32>().add(i),
                        )));
                    }
                } else {
                    invalid = true;
                }
                c = libc::CMSG_NXTHDR(&message, c);
            }
        }
        require(
            !invalid
                && message.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) == 0
                && files.len() <= 1
                && count > 0,
            "selected_bootstrap_ancillary",
        )?;
        offset += count as usize;
    }
    require(
        packet[0] == b'K' && files.len() == 1,
        "selected_bootstrap_packet",
    )?;
    let binding_sha256 = packet[1..].try_into().unwrap();
    unit.check()?;
    Ok(PendingSelection {
        root: root.to_owned(),
        workspace,
        authority: authority.into(),
        selector: files.pop().unwrap(),
        root_fd: root_fd.try_clone()?,
        binding_sha256,
    })
}
