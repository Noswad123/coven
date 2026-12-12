//! Owned bounded children. An ACK is never native proof.
use super::{budget::ControlUnit, *};
use n::WireData;
use std::{
    fs::File,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileExt, MetadataExt},
            process::CommandExt,
        },
    },
    path::Path,
    process::{Child, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

pub(super) struct SelectedWorker {
    file: File,
    identity: (u64, u64, u64, std::time::SystemTime),
    source: ExactRef,
    build: ExactRef,
    response_limit: usize,
}
impl SelectedWorker {
    pub(super) fn select(
        file: File,
        source: ExactRef,
        build: ExactRef,
        response_limit: usize,
    ) -> Result<Self> {
        use sha2::{Digest, Sha256};
        source.validate()?;
        build.validate()?;
        require((1..=MIB).contains(&response_limit), "team_worker_limit")?;
        let m = file.metadata()?;
        require(
            m.is_file() && m.nlink() == 1 && m.len() <= 256 * MIB as u64,
            "team_worker_executable",
        )?;
        let mut hash = Sha256::new();
        let mut bytes = 0u64;
        let mut buf = [0; 16384];
        loop {
            let n = file.read_at(&mut buf, bytes)?;
            if n == 0 {
                break;
            }
            bytes += n as u64;
            require(bytes <= m.len(), "team_worker_executable")?;
            hash.update(&buf[..n]);
        }
        require(
            bytes == m.len() && format!("{:x}", hash.finalize()) == build.sha256,
            "team_worker_executable",
        )?;
        let selected = Self {
            file,
            identity: (m.dev(), m.ino(), m.len(), m.modified()?),
            source,
            build,
            response_limit,
        };
        selected.check()?;
        Ok(selected)
    }
    pub(super) fn check(&self) -> Result<()> {
        let m = self.file.metadata()?;
        require(
            m.is_file()
                && m.nlink() == 1
                && (m.dev(), m.ino(), m.len(), m.modified()?) == self.identity,
            "team_worker_executable",
        )
    }
    pub(super) fn matches(&self, profile: &crate::native_profile::NativeProfile) -> bool {
        self.source == profile.data().djinn_source_ref
            && self.build == profile.data().djinn_build_ref
    }
}
pub(super) struct WorkerInput {
    _file: tempfile::NamedTempFile,
    read: File,
    selector: String,
    nonce: String,
    request: Vec<u8>,
    #[cfg(test)]
    barrier: Option<std::os::unix::net::UnixStream>,
    #[cfg(test)]
    publication: Option<ControlledPublication>,
}
impl WorkerInput {
    pub(super) fn freeze(root: &Path, bytes: &[u8], selector: String) -> Result<Self> {
        schema::id(&selector)?;
        require(
            bytes.len() <= MIB && encode(&n::parse_json(bytes)?)? == bytes,
            "team_worker_request",
        )?;
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        file.write_all(bytes)?;
        file.as_file().sync_all()?;
        let read = File::open(file.path())?;
        Ok(Self {
            _file: file,
            read,
            selector,
            nonce: n::raw_sha256(&super::host::random()?),
            request: bytes.to_vec(),
            #[cfg(test)]
            barrier: None,
            #[cfg(test)]
            publication: None,
        })
    }
    pub(super) fn matches(&self, bytes: &[u8]) -> bool {
        self.request == bytes
    }
    pub(super) fn matches_binding(&self, binding: &str) -> bool {
        self.selector == binding
    }
    #[cfg(test)]
    pub(super) fn controlled_barrier(mut self) -> Result<(Self, ControlledReadiness)> {
        let (parent, child) = std::os::unix::net::UnixStream::pair()?;
        parent.set_nonblocking(true)?;
        let readiness = ControlledReadiness {
            ipc: parent,
            bytes: vec![],
            nonce: self.nonce.clone(),
            selector: self.selector.clone(),
        };
        self.barrier = Some(child);
        Ok((self, readiness))
    }
    #[cfg(test)]
    pub(super) fn controlled_admit_running(
        self,
        root: &Path,
        state: File,
        outcome: &[u8],
    ) -> Result<Self> {
        let value = n::parse_json(outcome)?;
        require(
            outcome.len() <= MIB
                && value["admit_request"] == n::parse_json(&self.request)?
                && value["observation"]["state"] == "running",
            "controlled_producer_scenario",
        )?;
        crate::coordination::wire::pair(&value["admit_request"], &value["admit_receipt"])?;
        let request = self.request.clone();
        self.controlled_publish(root, state, &n::parse_json(&request)?, outcome)
    }
    #[cfg(test)]
    pub(super) fn controlled_publish(
        mut self,
        root: &Path,
        state: File,
        request: &serde_json::Value,
        outcome: &[u8],
    ) -> Result<Self> {
        let value = n::parse_json(outcome)?;
        let operation = request["operation"]
            .as_str()
            .ok_or(crate::Error("controlled_producer_scenario"))?;
        require(
            matches!(operation, "reserve" | "admit" | "cancel")
                && outcome.len() <= MIB
                && encode(request)? == self.request
                && value[format!("{operation}_request")] == *request,
            "controlled_producer_scenario",
        )?;
        crate::coordination::wire::pair(request, &value[format!("{operation}_receipt")])?;
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        file.write_all(&(self.request.len() as u32).to_be_bytes())?;
        file.write_all(&self.request)?;
        file.write_all(&(outcome.len() as u32).to_be_bytes())?;
        file.write_all(outcome)?;
        file.as_file().sync_all()?;
        let read = File::open(file.path())?;
        self.publication = Some(ControlledPublication {
            _file: file,
            read,
            state,
        });
        Ok(self)
    }
}
#[cfg(test)]
struct ControlledPublication {
    _file: tempfile::NamedTempFile,
    read: File,
    state: File,
}
#[cfg(test)]
pub(super) struct ControlledReadiness {
    ipc: std::os::unix::net::UnixStream,
    bytes: Vec<u8>,
    nonce: String,
    selector: String,
}
#[cfg(test)]
impl ControlledReadiness {
    pub(super) fn poll(&mut self, unit: &ControlUnit) -> Result<bool> {
        unit.check()?;
        loop {
            let mut byte = [0];
            match self.ipc.read(&mut byte) {
                Ok(0) => return Err(crate::Error("team_worker_readiness")),
                Ok(_) if byte[0] == b'\n' => break,
                Ok(_) => {
                    require(self.bytes.len() < 1024, "team_worker_readiness_limit")?;
                    self.bytes.push(byte[0]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
        let ack: ControlledAck = serde_json::from_value(n::parse_json(&self.bytes)?)?;
        require(
            ack.protocol == "ControlledProducer"
                && ack.ready
                && ack.nonce == self.nonce
                && ack.selector == self.selector,
            "team_worker_readiness",
        )?;
        Ok(true)
    }
    pub(super) fn release(&mut self) -> Result<()> {
        self.ipc.write_all(b"G")?;
        Ok(())
    }
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlledAck {
    protocol: String,
    nonce: String,
    selector: String,
    ready: bool,
}
pub(super) struct OwnedWorker {
    _authorization: super::effect::AuthorizedInvocation,
    child: Child,
    stdout: ChildStdout,
    input: WorkerInput,
    output: Vec<u8>,
    limit: usize,
    eof: bool,
    reaped: bool,
    invalid: bool,
}
#[derive(Debug, PartialEq, Eq)]
pub(super) enum WorkerPoll {
    Pending,
    Acknowledged,
    Unknown,
}
impl OwnedWorker {
    // The sealed effect gateway consumes its permit before this invocation.
    pub(super) fn spawn(
        selected: &SelectedWorker,
        input: WorkerInput,
        _authorization: super::effect::AuthorizedInvocation,
    ) -> Result<Self> {
        let fd = input.read.as_raw_fd();
        let executable_fd = selected.file.as_raw_fd();
        let mut command = Command::new("/proc/self/fd/198");
        command
            .env_clear()
            .env("LANG", "C")
            .env("LC_ALL", "C")
            .args(["--request", "/proc/self/fd/197"])
            .current_dir(
                input
                    ._file
                    .path()
                    .parent()
                    .ok_or(crate::Error("team_worker_request"))?,
            )
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(test)]
        command
            .env("CONTROLLED_NONCE", &input.nonce)
            .env("CONTROLLED_SELECTOR", &input.selector);
        #[cfg(test)]
        let barrier_fd = input.barrier.as_ref().map(AsRawFd::as_raw_fd);
        #[cfg(not(test))]
        let barrier_fd: Option<i32> = None;
        if barrier_fd.is_some() {
            command.env("CONTROLLED_BARRIER", "1");
        }
        #[cfg(test)]
        let publication = input
            .publication
            .as_ref()
            .map(|p| (p.read.as_raw_fd(), p.state.as_raw_fd()));
        #[cfg(not(test))]
        let publication: Option<(i32, i32)> = None;
        if publication.is_some() {
            command.env("CONTROLLED_ADMIT_RUNNING", "1");
        }
        // SAFETY: only async-signal-safe descriptor operations run after fork.
        unsafe {
            command.pre_exec(move || {
                // Copy all sources out of the fixed target range before dup2;
                // selected source descriptors may themselves be 196..198.
                let executable = libc::fcntl(executable_fd, libc::F_DUPFD_CLOEXEC, 200);
                let request = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 200);
                let ipc = barrier_fd.map(|fd| libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 200));
                let producer = publication.map(|(read, state)| {
                    (
                        libc::fcntl(read, libc::F_DUPFD_CLOEXEC, 200),
                        libc::fcntl(state, libc::F_DUPFD_CLOEXEC, 200),
                    )
                });
                if executable < 0
                    || request < 0
                    || ipc.is_some_and(|fd| fd < 0)
                    || libc::dup2(executable, 198) < 0
                    || libc::dup2(request, 197) < 0
                    || ipc.is_some_and(|fd| libc::dup2(fd, 196) < 0)
                    || producer.is_some_and(|(read, state)| {
                        read < 0
                            || state < 0
                            || libc::dup2(read, 195) < 0
                            || libc::dup2(state, 194) < 0
                    })
                {
                    return Err(std::io::Error::last_os_error());
                }
                libc::close(executable);
                libc::close(request);
                if let Some(fd) = ipc {
                    libc::close(fd);
                }
                if let Some((read, state)) = producer {
                    libc::close(read);
                    libc::close(state);
                }
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or(crate::Error("team_worker_pipe"))?;
        // SAFETY: this is the owned pipe endpoint.
        let nonblocking = unsafe {
            let flags = libc::fcntl(stdout.as_raw_fd(), libc::F_GETFL);
            flags >= 0
                && libc::fcntl(stdout.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0
        };
        if !nonblocking {
            let _ = child.kill();
            let _ = child.wait();
            return Err(crate::Error("team_worker_pipe"));
        }
        Ok(Self {
            _authorization,
            child,
            stdout,
            input,
            output: Vec::with_capacity(selected.response_limit),
            limit: selected.response_limit,
            eof: false,
            reaped: false,
            invalid: false,
        })
    }
    #[cfg(test)]
    pub(super) fn controlled_spawn(selected: &SelectedWorker, input: WorkerInput) -> Result<Self> {
        Self::spawn(
            selected,
            input,
            super::effect::controlled_producer_invocation(),
        )
    }
    pub(super) fn poll(&mut self, unit: &ControlUnit) -> Result<WorkerPoll> {
        unit.check()?;
        // Bounded quantum prevents a writable child starving its sibling/stop.
        for _ in 0..16 {
            let mut buf = [0; 8192];
            let cap = buf
                .len()
                .min(self.limit.saturating_sub(self.output.len()) + 1);
            match self.stdout.read(&mut buf[..cap]) {
                Ok(0) => {
                    self.eof = true;
                    break;
                }
                Ok(n) => {
                    if self.output.len() + n > self.limit {
                        self.invalid = true;
                        break;
                    }
                    self.output.extend_from_slice(&buf[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.invalid = true;
                    break;
                }
            }
            unit.check()?;
        }
        if let Some(status) = self.child.try_wait()? {
            self.reaped = true;
            self.invalid |= !status.success();
        }
        if self.invalid {
            return Ok(WorkerPoll::Unknown);
        }
        if !self.reaped || !self.eof {
            return Ok(WorkerPoll::Pending);
        }
        #[cfg(test)]
        {
            let ack = n::parse_json(&self.output)
                .and_then(|v| Ok(serde_json::from_value::<ControlledAck>(v)?));
            Ok(match ack {
                Ok(a)
                    if a.protocol == "ControlledProducer"
                        && a.ready
                        && a.nonce == self.input.nonce
                        && a.selector == self.input.selector =>
                {
                    WorkerPoll::Acknowledged
                }
                _ => WorkerPoll::Unknown,
            })
        }
        #[cfg(not(test))]
        {
            Ok(WorkerPoll::Unknown)
        }
    }
    fn signal(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
        }
    }
    fn reap(&mut self) -> bool {
        if !self.reaped {
            self.reaped = self.child.try_wait().is_ok_and(|s| s.is_some());
        }
        self.reaped
    }
}
impl Drop for OwnedWorker {
    fn drop(&mut self) {
        if !self.reaped {
            self.signal();
            // Local reap is resource cleanup, not native termination proof.
            // Kernel stalls can defeat this final owned-handle fallback.
            let _ = self.child.wait();
        }
    }
}
pub(super) struct WorkerPool {
    children: [Option<OwnedWorker>; 2],
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WorkerId {
    slot: usize,
    nonce: String,
}
impl WorkerPool {
    pub(super) fn consume_reaped(&mut self) -> Result<()> {
        require(self.all_reaped(), "dispatcher_workers_not_reaped")?;
        for child in &mut self.children {
            child.take();
        }
        Ok(())
    }
    pub(super) fn is_empty(&self) -> bool {
        self.children.iter().all(Option::is_none)
    }
    pub(super) fn new() -> Self {
        Self {
            children: [None, None],
        }
    }
    pub(super) fn available(&self) -> bool {
        self.children.iter().any(Option::is_none)
    }
    pub(super) fn insert(&mut self, child: OwnedWorker) -> Result<WorkerId> {
        let slot = self
            .children
            .iter()
            .position(Option::is_none)
            .ok_or(crate::Error("team_worker_pool_full"))?;
        let id = WorkerId {
            slot,
            nonce: child.input.nonce.clone(),
        };
        self.children[slot] = Some(child);
        Ok(id)
    }
    pub(super) fn poll(&mut self, unit: &ControlUnit) -> Result<Vec<(WorkerId, WorkerPoll)>> {
        self.children
            .iter_mut()
            .enumerate()
            .filter_map(|(slot, child)| {
                child.as_mut().map(|child| {
                    child.poll(unit).map(|poll| {
                        (
                            WorkerId {
                                slot,
                                nonce: child.input.nonce.clone(),
                            },
                            poll,
                        )
                    })
                })
            })
            .collect()
    }
    pub(super) fn retire(&mut self, id: &WorkerId) -> Result<()> {
        let slot = self
            .children
            .get_mut(id.slot)
            .ok_or(crate::Error("team_worker_binding"))?;
        let child = slot.as_mut().ok_or(crate::Error("team_worker_binding"))?;
        require(
            child.input.nonce == id.nonce && child.reap(),
            "team_worker_not_reaped",
        )?;
        slot.take();
        Ok(())
    }
    pub(super) fn stop_and_join(&mut self, deadline: Instant) -> bool {
        self.begin_stop();
        loop {
            let mut all = true;
            for child in self.children.iter_mut().flatten() {
                all &= child.reap();
            }
            if all {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(
                Duration::from_millis(10).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
    pub(super) fn begin_stop(&mut self) {
        for child in self.children.iter_mut().flatten() {
            child.signal();
        }
    }
    pub(super) fn all_reaped(&mut self) -> bool {
        let mut all = true;
        for child in self.children.iter_mut().flatten() {
            all &= child.reap();
        }
        all
    }
}
