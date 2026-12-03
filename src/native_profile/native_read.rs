//! Linux read-only selected CLI adapter. No provider, authority parsing or discovery.
use super::{
    trust::{ReadOperation, SelectedExecutable, SelectedRead, identity},
    *,
};
use crate::coordination::{codec, wire};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

/// Trusted host code resolves current historical-read authority, including
/// revocation/expiry, for this exact store, operation and selector. Not execution
/// consent and never implemented from an actor label or serialized grant alone.
pub(crate) trait HistoricalReadAuthority: Send + Sync {
    fn authorize(
        &self,
        binding: &StoreBinding,
        operation: ReadOperation,
        selector: &Value,
    ) -> Result<()>;
}

pub(crate) struct NativeRead {
    executable: SelectedExecutable,
    store_path: PathBuf,
    scratch_path: PathBuf,
    scratch: File,
    authorizer: Box<dyn HistoricalReadAuthority>,
    mode: Mode,
    budget: Duration,
}

fn directory(path: &Path) -> Result<File> {
    let text = path.to_str().ok_or(crate::Error("native_read_path"))?;
    // Reuse pilot root grammar, including rejection of lexical aliases.
    wire::roots(&serde_json::json!([text]))?;
    let mut dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/")?;
    for part in path.components() {
        if let Component::Normal(part) = part {
            use std::os::unix::ffi::OsStrExt;
            let name = std::ffi::CString::new(part.as_bytes())
                .map_err(|_| crate::Error("native_read_path"))?;
            // SAFETY: live owned dir fd, fixed NUL-terminated component; returns
            // a new owned descriptor without following symlink components.
            let fd = unsafe {
                libc::openat(
                    dir.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            require(fd >= 0, "native_read_directory_unavailable")?;
            dir = unsafe { File::from_raw_fd(fd) };
        }
    }
    private(&dir)?;
    Ok(dir)
}

fn private(file: &File) -> Result<()> {
    let m = file.metadata()?;
    // SAFETY: geteuid has no preconditions.
    require(
        m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0,
        "native_read_directory_not_private",
    )
}

impl NativeRead {
    pub(crate) fn new(
        executable: SelectedExecutable,
        store_path: PathBuf,
        scratch_path: PathBuf,
        authorizer: Box<dyn HistoricalReadAuthority>,
    ) -> Result<Self> {
        executable.check()?;
        require(
            executable.file.metadata()?.mode() & 0o111 != 0,
            "native_read_not_executable",
        )?;
        wire::roots(&serde_json::json!([store_path
            .to_str()
            .ok_or(crate::Error("native_read_path"))?]))?;
        let scratch = directory(&scratch_path)?;
        Ok(Self {
            executable,
            store_path,
            scratch_path,
            scratch,
            authorizer,
            mode: Mode::OperatorNative,
            budget: Duration::from_secs(3),
        })
    }

    fn scratch_current(&self) -> Result<()> {
        require(
            identity(&directory(&self.scratch_path)?)? == identity(&self.scratch)?,
            "native_read_scratch_changed",
        )
    }

    fn invoke(
        &self,
        binding: &StoreBinding,
        operation: ReadOperation,
        request: &[u8],
    ) -> Result<Vec<u8>> {
        self.scratch_current()?;
        let mut input = tempfile::Builder::new()
            .prefix(".coven-selected-read-")
            .tempfile_in(&self.scratch_path)?;
        let result = (|| {
            input.write_all(request)?;
            input.flush()?;
            self.scratch_current()?;
            let verb = match operation {
                ReadOperation::Lookup => "lookup",
                ReadOperation::Inspect => "inspect",
                ReadOperation::Result => "result",
                ReadOperation::ResultRead => "result-read",
            };
            // The kernel opens this exact descriptor before CLOEXEC closes it. Never
            // execute a mutable pathname, PATH lookup, shell, or ordinary session run.
            let mut command = Command::new(format!(
                "/proc/self/fd/{}",
                self.executable.file.as_raw_fd()
            ));
            command
                .env_clear()
                .env("LANG", "C")
                .env("LC_ALL", "C")
                .env("TMPDIR", &self.scratch_path)
                .current_dir(&self.scratch_path)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .args(["worker", verb, "--store"])
                .arg(&self.store_path)
                .arg("--request")
                .arg(input.path())
                // IDs may start with '-'; equals-form preserves them as values.
                .arg(format!("--expected-authority-id={}", binding.authority_id))
                .arg(format!(
                    "--expected-workspace-id={}",
                    binding.workspace_binding.workspace_id
                ))
                .arg(format!(
                    "--expected-epoch={}",
                    binding.workspace_binding.epoch_id
                ))
                .arg(format!(
                    "--expected-store-device={}",
                    binding.root_identity.device
                ))
                .arg(format!(
                    "--expected-store-inode={}",
                    binding.root_identity.inode
                ));
            if operation == ReadOperation::ResultRead {
                command.arg("--trust-local-controller");
            }
            let mut child = OwnedChild(
                command
                    .spawn()
                    .map_err(|_| crate::Error("native_read_spawn_unavailable"))?,
            );
            let result = (|| {
                let mut stdout = child
                    .0
                    .stdout
                    .take()
                    .ok_or(crate::Error("native_read_pipe"))?;
                let fd = stdout.as_raw_fd();
                // SAFETY: owned read pipe fd. Nonblocking reads keep both output and
                // child completion within the cooperative deadline without threads.
                let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
                require(
                    flags >= 0
                        && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0,
                    "native_read_pipe",
                )?;
                let cap = if operation == ReadOperation::ResultRead {
                    128 * 1024
                } else {
                    256 * 1024
                };
                let deadline = Instant::now() + self.budget;
                let mut bytes = Vec::new();
                let mut eof = false;
                loop {
                    require(Instant::now() < deadline, "native_read_deadline")?;
                    let mut chunk = [0u8; 4096];
                    match stdout.read(&mut chunk) {
                        Ok(0) => eof = true,
                        Ok(n) => {
                            require(bytes.len() + n <= cap, "native_read_response_limit")?;
                            bytes.extend_from_slice(&chunk[..n]);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => return Err(crate::Error("native_read_pipe")),
                    }
                    if let Some(status) = child.0.try_wait()? {
                        if eof {
                            let value = crate::native_delivery::parse_json(&bytes)?;
                            require(
                                value["selector"] == crate::native_delivery::parse_json(request)?,
                                "native_profile_selector_mismatch",
                            )?;
                            let positive =
                                matches!(value["outcome"].as_str(), Some("found" | "available"));
                            let absent = matches!(
                                value["outcome"].as_str(),
                                Some("not_found" | "not_available")
                            );
                            require(
                                (positive && status.code() == Some(0))
                                    || (absent && status.code() == Some(2)),
                                "native_read_unavailable",
                            )?;
                            return Ok(bytes);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            })();
            // Every success/error path stops and reaps the exact owned child before
            // deleting its request file or exposing output. Never signal a read PID.
            child.stop()?;
            result
        })();
        input
            .close()
            .map_err(|_| crate::Error("native_read_request_cleanup"))?;
        self.scratch_current()?;
        result
    }
}

struct OwnedChild(Child);
impl OwnedChild {
    fn stop(&mut self) -> Result<()> {
        if self.0.try_wait()?.is_none() {
            self.0
                .kill()
                .map_err(|_| crate::Error("native_read_stop_failed"))?;
        }
        self.0
            .wait()
            .map_err(|_| crate::Error("native_read_reap_failed"))?;
        Ok(())
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn selector(operation: ReadOperation, request: &[u8], binding: &StoreBinding) -> Result<Value> {
    require(request.len() <= 256 * 1024, "native_read_request_limit")?;
    let s = crate::native_delivery::parse_json(request)?;
    if operation == ReadOperation::Lookup {
        wire::lookup(
            &serde_json::json!({"contract":codec::CONTRACT,"selector":s,"outcome":"not_found","receipt_ref":null,"receipt":null,"current":null}),
            None,
        )?;
    } else if operation != ReadOperation::ResultRead {
        let mut response = serde_json::json!({"contract":codec::CONTRACT,"selector":s,"outcome":"not_found","observation":null});
        if operation == ReadOperation::Result {
            response["seal"] = Value::Null;
            response["seal_ref"] = Value::Null;
        }
        wire::read_response(&response, operation == ReadOperation::Result, None)?;
    } else {
        fields(
            &s,
            "contract caller reservation_ref seal_ref artifact_ref offset max_bytes",
        )?;
        require(
            s["contract"] == RESULT_READ
                && s["offset"].as_u64().is_some_and(|n| n <= 1048576)
                && s["max_bytes"]
                    .as_u64()
                    .is_some_and(|n| (1..=16384).contains(&n)),
            "native_read_selector",
        )?;
        for key in ["reservation_ref", "seal_ref", "artifact_ref"] {
            wire::request(
                &serde_json::json!({"contract":codec::CONTRACT,"operation":"cancel","caller":s["caller"],"request_id":"read-selector",
                "payload":{"reservation_ref":s[key],"execution_id":null}}),
            )?;
        }
    }
    require(
        s["caller"]["authority_id"] == binding.authority_id,
        "native_read_authority_mismatch",
    )?;
    Ok(s)
}

impl SelectedRead for NativeRead {
    fn provenance(&self) -> Mode {
        self.mode
    }
    fn executable_binding(
        &self,
    ) -> Option<(
        &FileIdentity,
        &crate::native_delivery::wire::ExactRef,
        &crate::native_delivery::wire::ExactRef,
    )> {
        Some((
            &self.executable.identity,
            &self.executable.source_ref,
            &self.executable.build_ref,
        ))
    }
    fn check_binding(&self, root: &File, binding: &StoreBinding) -> Result<()> {
        private(root)?;
        require(
            identity(root)? == binding.root_identity,
            "native_profile_root_changed",
        )
        // Actual private authority/workspace/epoch are checked by the selected
        // runtime against its one verified response snapshot, not a preflight.
    }
    fn read(
        &self,
        root: &File,
        binding: &StoreBinding,
        operation: ReadOperation,
        request: &[u8],
    ) -> Result<Vec<u8>> {
        let selected = selector(operation, request, binding)?;
        self.authorizer.authorize(binding, operation, &selected)?;
        self.check_binding(root, binding)?;
        self.executable.check()?;
        let raw = self.invoke(binding, operation, request);
        // Recheck revocation even when the child returned an error. It has
        // already stopped and been reaped before this callback can release data.
        self.authorizer.authorize(binding, operation, &selected)?;
        self.check_binding(root, binding)?;
        self.executable.check()?;
        raw
    }
}

#[cfg(test)]
mod tests;
