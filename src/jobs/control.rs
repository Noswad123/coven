//! Cooperative same-UID control receipts, never PID or backend-liveness authority.
use super::store::{self, JobStore};
use crate::error::{Error, Result};
use serde_json::{Value, json};
use std::fs::File;
use std::mem::{size_of, zeroed};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

const CONTRACT: &str = "coven.job-control.v1";
const ATTEMPT_CONTRACT: &str = "coven.attempt-control.v1";
const CAP: usize = 4096;
const CLIENTS: usize = 8;
const EXPIRY: Duration = Duration::from_millis(250);
const RECORD_CAP: usize = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Identity {
    Job,
    Attempt,
}
impl Identity {
    fn contract(self) -> &'static str {
        match self {
            Self::Job => CONTRACT,
            Self::Attempt => ATTEMPT_CONTRACT,
        }
    }
    fn key(self) -> &'static str {
        match self {
            Self::Job => "job_id",
            Self::Attempt => "attempt_id",
        }
    }
    fn valid(self, id: &str) -> bool {
        match self {
            Self::Job => store::valid_id(id),
            Self::Attempt => super::attempts::valid_id(id),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum AttemptPhase {
    Preparing,
    Provisioning,
    ValidatingCheckout,
    RunningWorkflow,
}
impl AttemptPhase {
    fn name(self) -> &'static str {
        match self {
            Self::Preparing => "preparing",
            Self::Provisioning => "provisioning",
            Self::ValidatingCheckout => "validating_checkout",
            Self::RunningWorkflow => "running_workflow",
        }
    }
}

fn failure() -> Error {
    Error("job_control_unconfirmed")
}
fn nonce(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}
fn keys(value: &Value, expected: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|o| o.len() == expected.len() && expected.iter().all(|k| o.contains_key(*k)))
}

/// Small normalized sidecar only: never clone an arbitrary record control object.
pub(super) fn registration(value: &Value, id: &str) -> Value {
    registration_for(value, id, Identity::Job)
}

pub(super) fn attempt_registration(value: &Value, id: &str) -> Value {
    registration_for(value, id, Identity::Attempt)
}

/// Removal already owns history/store admission. Descriptor-only, nonlocking,
/// and never connects: any endpoint entry means removal is not admitted.
/// The caller separately validates the selected record's terminal state.
pub(super) fn removal_admission(
    directory: &File,
    record: &Value,
    id: &str,
) -> std::result::Result<(), &'static str> {
    let mut stat: libc::stat = unsafe { zeroed() };
    if unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            c"control.sock".as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } == 0
    {
        return Err("job_remove_control_endpoint_present");
    }
    if std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT) {
        return Err("job_remove_control_unavailable");
    }
    if !store::valid_id(id)
        || !record.is_object()
        || (!record["control"].is_null()
            && (record["control"]["contract"] != CONTRACT
                || registration(&record["control"], id) != record["control"]))
    {
        return Err("job_remove_control_registration_invalid");
    }
    Ok(())
}

fn registration_for(value: &Value, id: &str, identity: Identity) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    if !keys(
        value,
        &["contract", identity.key(), "instance_id", "endpoint"],
    ) || value["contract"] != identity.contract()
        || value[identity.key()] != id
        || !identity.valid(id)
        || !nonce(&value["instance_id"])
        || value["endpoint"] != "control.sock"
    {
        return json!({"invalid":true});
    }
    let mut reg = json!({"contract":identity.contract(),"instance_id":value["instance_id"].as_str().unwrap(),"endpoint":"control.sock"});
    reg[identity.key()] = json!(id);
    reg
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Starting,
    Running,
    Stopping,
    Finalizing,
}
impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Finalizing => "finalizing",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Node {
    dev: u64,
    ino: u64,
}
fn node(directory: &File) -> Result<Node> {
    let mut stat: libc::stat = unsafe { zeroed() };
    if unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            c"control.sock".as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
        || stat.st_mode & libc::S_IFMT != libc::S_IFSOCK
        || !uid_matches(stat.st_uid)
    {
        return Err(failure());
    }
    Ok(Node {
        dev: stat.st_dev,
        ino: stat.st_ino,
    })
}
fn uid_matches(uid: libc::uid_t) -> bool {
    uid == unsafe { libc::geteuid() }
}
fn peer(fd: RawFd) -> Result<()> {
    let mut cred: libc::ucred = unsafe { zeroed() };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    } != 0
        || len as usize != size_of::<libc::ucred>()
        || !uid_matches(cred.uid)
    {
        return Err(failure());
    }
    Ok(())
}
fn socket() -> Result<OwnedFd> {
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if fd < 0 {
        Err(failure())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}
fn address(directory: &File) -> libc::sockaddr_un {
    let mut address: libc::sockaddr_un = unsafe { zeroed() };
    address.sun_family = libc::AF_UNIX as _;
    let path = format!("/proc/self/fd/{}/control.sock", directory.as_raw_fd());
    for (dst, src) in address.sun_path.iter_mut().zip(path.bytes()) {
        *dst = src as _;
    }
    address
}
fn frame(value: &Value) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(value).map_err(|_| failure())?;
    if body.len() > CAP {
        return Err(failure());
    }
    let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
    bytes.extend(body);
    Ok(bytes)
}

struct Connection {
    fd: OwnedFd,
    expires: Instant,
    input: Vec<u8>,
    output: Vec<u8>,
    written: usize,
}
impl Connection {
    fn new(fd: OwnedFd) -> Self {
        Self {
            fd,
            expires: Instant::now() + EXPIRY,
            input: Vec::new(),
            output: Vec::new(),
            written: 0,
        }
    }
    // At most one header read and one body read per call, never wait for EOF.
    fn receive(&mut self) -> Result<Option<Value>> {
        for _ in 0..2 {
            let target = if self.input.len() < 4 {
                4
            } else {
                let length = u32::from_be_bytes(self.input[..4].try_into().unwrap()) as usize;
                if length == 0 || length > CAP {
                    return Err(failure());
                }
                4 + length
            };
            if self.input.len() == target && target > 4 {
                return crate::strict_json::decode(&self.input[4..])
                    .map(Some)
                    .map_err(|_| failure());
            }
            let mut bytes = [0u8; CAP];
            let count = unsafe {
                libc::recv(
                    self.fd.as_raw_fd(),
                    bytes.as_mut_ptr().cast(),
                    target - self.input.len(),
                    libc::MSG_DONTWAIT,
                )
            };
            if count == 0 {
                return Err(failure());
            }
            if count < 0 {
                return if std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock {
                    Ok(None)
                } else {
                    Err(failure())
                };
            }
            self.input.extend_from_slice(&bytes[..count as usize]);
        }
        if self.input.len() > 4
            && self.input.len()
                == 4 + u32::from_be_bytes(self.input[..4].try_into().unwrap()) as usize
        {
            crate::strict_json::decode(&self.input[4..])
                .map(Some)
                .map_err(|_| failure())
        } else {
            Ok(None)
        }
    }
    fn send(&mut self) -> Result<bool> {
        let bytes = &self.output[self.written..];
        let count = unsafe {
            libc::send(
                self.fd.as_raw_fd(),
                bytes.as_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        };
        if count < 0 {
            return if std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock {
                Ok(false)
            } else {
                Err(failure())
            };
        }
        if count == 0 {
            return Err(failure());
        }
        self.written += count as usize;
        Ok(self.written == self.output.len())
    }
}

pub(super) struct Owner {
    identity: Identity,
    detail: AttemptPhase,
    directory: File,
    listener: Option<OwnedFd>,
    node: Node,
    registration: Value,
    phase: Phase,
    was_ready: bool,
    accepted: bool,
    clients: Vec<Connection>,
}
impl Owner {
    pub(super) fn bind(directory: File, job_id: &str) -> Result<Self> {
        Self::bind_identity(directory, job_id, Identity::Job)
    }
    pub(super) fn bind_attempt(directory: File, id: &str) -> Result<Self> {
        Self::bind_identity(directory, id, Identity::Attempt).map_err(|error| {
            if error.code() == "job_control_unconfirmed" {
                Error("attempt_control_unconfirmed")
            } else {
                error
            }
        })
    }
    pub(super) fn attempt_phase(&mut self, phase: AttemptPhase) {
        if self.identity == Identity::Attempt && self.phase == Phase::Running {
            self.detail = phase;
        }
    }
    fn bind_identity(directory: File, id: &str, identity: Identity) -> Result<Self> {
        if !identity.valid(id) {
            return Err(Error(if identity == Identity::Job {
                "job_id_invalid"
            } else {
                "attempt_id_invalid"
            }));
        }
        let instance = crate::platform::random_uuid_hex().map_err(|_| failure())?;
        let listener = socket()?;
        let address = address(&directory);
        // bind refuses every existing entry; never opportunistically unlink.
        if unsafe {
            libc::bind(
                listener.as_raw_fd(),
                (&address as *const libc::sockaddr_un).cast(),
                size_of::<libc::sockaddr_un>() as _,
            )
        } != 0
        {
            return Err(failure());
        }
        let mut owner = Self {
            identity,
            detail: AttemptPhase::Preparing,
            node: node(&directory)?,
            directory,
            listener: Some(listener),
            registration: {
                let mut value = json!({"contract":identity.contract(),"instance_id":instance,"endpoint":"control.sock"});
                value[identity.key()] = json!(id);
                value
            },
            phase: Phase::Starting,
            was_ready: false,
            accepted: false,
            clients: Vec::new(),
        };
        if unsafe { libc::listen(owner.listener.as_ref().unwrap().as_raw_fd(), CLIENTS as _) } != 0
        {
            owner.begin_finalizing();
            return Err(failure());
        }
        Ok(owner)
    }
    pub(super) fn registration(&self) -> Value {
        self.registration.clone()
    }
    /// Caller must already hold the actual, reset SignalLease.
    pub(super) fn ready(&mut self) {
        if self.phase == Phase::Starting {
            self.phase = Phase::Running;
            self.was_ready = true;
        }
    }
    pub(super) fn begin_finalizing(&mut self) {
        self.phase = Phase::Finalizing;
    }
    fn reply(&mut self, request: &Value) -> Result<Value> {
        if !keys(
            request,
            &[
                "contract",
                self.identity.key(),
                "instance_id",
                "op",
                "challenge",
            ],
        ) || request["contract"] != self.identity.contract()
            || request[self.identity.key()] != self.registration[self.identity.key()]
            || request["instance_id"] != self.registration["instance_id"]
            || !nonce(&request["challenge"])
            || !matches!(request["op"].as_str(), Some("status" | "cancel"))
        {
            return Err(failure());
        }
        let outcome = if request["op"] == "status" {
            "status"
        } else {
            match self.phase {
                Phase::Starting => return Err(failure()),
                Phase::Stopping => "already_stopping",
                Phase::Finalizing => "already_finishing",
                Phase::Running if self.accepted => "already_requested",
                Phase::Running => {
                    self.accepted = true;
                    "requested"
                }
            }
        };
        let mut response = request.clone();
        response["phase"] = json!(self.phase.name());
        response["outcome"] = json!(outcome);
        response["cancel_requested"] = json!(self.accepted);
        if self.identity == Identity::Attempt {
            response["detail_phase"] = json!(self.detail.name());
        }
        Ok(response)
    }
    /// Bounded, nonblocking. The caller applies the sticky receipt via its owned lease.
    pub(super) fn poll(&mut self, stopping: bool) -> bool {
        if !self.was_ready {
            return self.accepted;
        }
        if stopping && self.phase == Phase::Running {
            self.phase = Phase::Stopping;
        }
        for _ in 0..CLIENTS {
            if self.clients.len() == CLIENTS {
                break;
            }
            let fd = unsafe {
                libc::accept4(
                    self.listener.as_ref().unwrap().as_raw_fd(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                )
            };
            if fd < 0 {
                break;
            }
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            if peer(fd.as_raw_fd()).is_ok() {
                self.clients.push(Connection::new(fd));
            }
        }
        let clients = std::mem::take(&mut self.clients);
        for mut client in clients {
            if Instant::now() >= client.expires {
                continue;
            }
            if client.output.is_empty() {
                match client.receive() {
                    Ok(Some(request)) => match self.reply(&request).and_then(|r| frame(&r)) {
                        Ok(output) => client.output = output,
                        Err(_) => continue,
                    },
                    Ok(None) => {
                        self.clients.push(client);
                        continue;
                    }
                    Err(_) => continue,
                }
            }
            if matches!(client.send(), Ok(false)) {
                self.clients.push(client);
            }
        }
        self.accepted
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.clients.clear();
        self.listener.take();
        // Cooperative filesystem identity check, not a hostile same-UID CAS.
        if node(&self.directory).ok() == Some(self.node) {
            unsafe { libc::unlinkat(self.directory.as_raw_fd(), c"control.sock".as_ptr(), 0) };
        }
    }
}

fn wait(fd: RawFd, events: i16, deadline: Instant) -> Result<()> {
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(failure)?;
        let mut poll = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        let ms = remaining
            .as_millis()
            .saturating_add(1)
            .min(i32::MAX as u128) as i32;
        let result = unsafe { libc::poll(&mut poll, 1, ms) };
        if result > 0 {
            return if poll.revents & libc::POLLNVAL != 0 {
                Err(failure())
            } else {
                Ok(())
            };
        }
        if result == 0 {
            return Err(failure());
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return Err(failure());
        }
    }
}

fn exchange(directory: &File, registration: &Value, op: &str, deadline: Instant) -> Result<Value> {
    exchange_identity(directory, registration, op, deadline, Identity::Job)
}

pub(super) fn attempt_exchange(
    directory: &File,
    registration: &Value,
    op: &str,
    deadline: Instant,
) -> Result<Value> {
    exchange_identity(directory, registration, op, deadline, Identity::Attempt)
        .map_err(|_| Error("attempt_control_unconfirmed"))
}

fn exchange_identity(
    directory: &File,
    registration: &Value,
    op: &str,
    deadline: Instant,
    identity: Identity,
) -> Result<Value> {
    if Instant::now() >= deadline {
        return Err(failure());
    }
    let before = node(directory)?;
    let fd = socket()?;
    let address = address(directory);
    if unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&address as *const libc::sockaddr_un).cast(),
            size_of::<libc::sockaddr_un>() as _,
        )
    } != 0
    {
        // EAGAIN backlog saturation is unconfirmed, never retry the operation.
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(failure());
        }
        wait(fd.as_raw_fd(), libc::POLLOUT, deadline)?;
        let mut error: libc::c_int = 0;
        let mut len = size_of::<libc::c_int>() as libc::socklen_t;
        if unsafe {
            libc::getsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&mut error as *mut libc::c_int).cast(),
                &mut len,
            )
        } != 0
            || error != 0
            || len as usize != size_of::<libc::c_int>()
        {
            return Err(failure());
        }
    }
    peer(fd.as_raw_fd())?;
    if node(directory)? != before {
        return Err(failure());
    }
    let mut request = json!({"contract":identity.contract(),"instance_id":registration["instance_id"],"op":op,"challenge":crate::platform::random_uuid_hex().map_err(|_| failure())?});
    request[identity.key()] = registration[identity.key()].clone();
    let mut client = Connection::new(fd);
    client.output = frame(&request)?;
    loop {
        if Instant::now() >= deadline {
            return Err(failure());
        }
        if client.send()? {
            break;
        }
        wait(client.fd.as_raw_fd(), libc::POLLOUT, deadline)?;
    }
    let response = loop {
        if Instant::now() >= deadline {
            return Err(failure());
        }
        if let Some(value) = client.receive()? {
            break value;
        }
        wait(client.fd.as_raw_fd(), libc::POLLIN, deadline)?;
    };
    let mut response_keys = vec![
        "contract",
        identity.key(),
        "instance_id",
        "op",
        "challenge",
        "phase",
        "outcome",
        "cancel_requested",
    ];
    if identity == Identity::Attempt {
        response_keys.push("detail_phase");
    }
    if !keys(&response, &response_keys)
        || ["contract", identity.key(), "instance_id", "op", "challenge"]
            .iter()
            .any(|key| response[*key] != request[*key])
        || !valid_response(&response, op)
        || identity == Identity::Attempt
            && !matches!(
                response["detail_phase"].as_str(),
                Some("preparing" | "provisioning" | "validating_checkout" | "running_workflow")
            )
    {
        return Err(failure());
    }
    Ok(response)
}
fn valid_response(value: &Value, op: &str) -> bool {
    let Some(accepted) = value["cancel_requested"].as_bool() else {
        return false;
    };
    let phase = value["phase"].as_str();
    if !matches!(phase, Some("running" | "stopping" | "finalizing")) {
        return false;
    }
    if op == "status" {
        return value["outcome"] == "status";
    }
    match value["outcome"].as_str() {
        Some("requested" | "already_requested") => phase == Some("running") && accepted,
        Some("already_stopping") => phase == Some("stopping"),
        Some("already_finishing") => phase == Some("finalizing"),
        _ => false,
    }
}

fn envelope(
    id: &str,
    recorded: Option<&str>,
    response: Option<&Value>,
    diagnostic: Option<&str>,
    cancel: bool,
) -> Value {
    let terminal = recorded.is_some_and(|s| s != "running");
    let live = response.is_some();
    let phase = response.and_then(|r| r["phase"].as_str());
    let effective = if let Some(phase) = phase {
        phase
    } else if terminal {
        recorded.unwrap()
    } else {
        "interrupted_or_unknown"
    };
    let outcome = if live {
        response.unwrap()["outcome"].as_str().unwrap()
    } else if terminal {
        "already_recorded_terminal"
    } else {
        "owner_unconfirmed"
    };
    let mut output = json!({"contract":if cancel {"coven.job-cancel.v1"} else {"coven.job-status.v1"},
        "job_id":id,"recorded_status":recorded,"live_owner_phase":phase,"effective_status":effective,
        "source":if live {"live_owner"} else if terminal {"recorded_terminal"} else {"recorded_metadata"},
        "owner_state":if live {"confirmed"} else {"unconfirmed"},"diagnostic":diagnostic,
        "inspection":{"suggested_exit_code":if live || terminal {0} else {1},"metadata_diagnostic":null},
        "remote_cancellation_confirmed":false,"termination_confirmed":false});
    if cancel {
        output["outcome"] = json!(outcome);
        output["cancel_requested"] = json!(response.is_some_and(|r| r["cancel_requested"] == true));
    }
    output
}

pub(super) fn status(store: &JobStore, id: &str, budget: Duration) -> Result<Value> {
    inspect(store, id, budget, false)
}
pub(super) fn cancel(store: &JobStore, id: &str, budget: Duration) -> Result<Value> {
    inspect(store, id, budget, true)
}
fn inspect(store: &JobStore, id: &str, budget: Duration, cancel: bool) -> Result<Value> {
    let deadline = Instant::now().checked_add(budget).ok_or_else(failure)?;
    if !store::valid_id(id) {
        return Err(Error("job_id_invalid"));
    }
    let history = store
        .history_shared(deadline, &|| false)?
        .ok_or(Error("job_entry_missing"))?;
    let job = store.open_job(id)?;
    let initial = store::read_file(&job.directory, "running.json", RECORD_CAP).and_then(|bytes| {
        crate::strict_json::decode(&bytes).map_err(|_| Error("job_record_invalid"))
    });
    let reg = initial
        .as_ref()
        .ok()
        .filter(|value| store.recorded_status(id, value).ok() == Some("running"))
        .map_or(Value::Null, |value| registration(&value["control"], id));
    let final_record =
        store::read_file(&job.directory, "result.json", RECORD_CAP).and_then(|bytes| {
            crate::strict_json::decode(&bytes).map_err(|_| Error("job_record_invalid"))
        });
    let mut metadata_diagnostic = None;
    let recorded = match &final_record {
        Ok(value) => match store.recorded_status(id, value) {
            Ok(status) => Some(status),
            Err(_) => {
                metadata_diagnostic = Some("job_record_invalid");
                None
            }
        },
        Err(error) if error.code() == "job_entry_missing" => None,
        Err(_) => {
            metadata_diagnostic = Some("job_result_unavailable");
            None
        }
    }
    .or_else(|| {
        initial
            .as_ref()
            .ok()
            .and_then(|v| store.recorded_status(id, v).ok())
    });
    if recorded.is_none() && reg.is_null() {
        return Err(Error("job_record_unavailable"));
    }
    // All record bytes are captured. Do not hold history admission over IPC.
    drop(history);
    let supported = reg["contract"] == CONTRACT;
    let response = if supported {
        exchange(
            &job.directory,
            &reg,
            if cancel { "cancel" } else { "status" },
            deadline,
        )
        .ok()
    } else {
        None
    };
    let diagnostic = if response.is_some() {
        None
    } else if supported {
        Some("job_control_unconfirmed")
    } else {
        Some("job_control_unsupported")
    };
    let mut output = envelope(id, recorded, response.as_ref(), diagnostic, cancel);
    output["inspection"]["metadata_diagnostic"] = json!(metadata_diagnostic);
    Ok(output)
}

/// Cached registration only; this read-only view never rereads record files.
pub(super) fn probe_row(store: &JobStore, id: &str, reg: &Value, deadline: Instant) -> Value {
    let response = store
        .history_shared(deadline, &|| false)
        .and_then(|history| {
            let _history = history.ok_or(Error("job_entry_missing"))?;
            store.open_job(id)
        })
        .and_then(|job| exchange(&job.directory, reg, "status", deadline))
        .ok();
    envelope(
        id,
        Some("running"),
        response.as_ref(),
        if response.is_none() {
            Some("job_control_unconfirmed")
        } else {
            None
        },
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempt_and_job_control_identities_are_not_interchangeable() {
        let id = "attempt-12345678-1234-4234-8234-123456789abc";
        let reg = json!({"contract":ATTEMPT_CONTRACT,"attempt_id":id,
            "instance_id":"0".repeat(32),"endpoint":"control.sock"});
        assert_eq!(attempt_registration(&reg, id), reg);
        assert_eq!(registration(&reg, "job-test"), json!({"invalid":true}));
        let job = json!({"contract":CONTRACT,"job_id":"job-test","instance_id":"0".repeat(32),"endpoint":"control.sock"});
        assert_eq!(attempt_registration(&job, id), json!({"invalid":true}));
        let mut forged = reg.clone();
        forged["job_id"] = json!("job-test");
        assert_eq!(attempt_registration(&forged, id), json!({"invalid":true}));
        assert_eq!(registration(&job, "job-test"), job);
    }
    use std::fs;
    use std::io::Write;
    use std::os::unix::{fs::symlink, net::UnixStream};
    use std::path::PathBuf;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    struct Fixture {
        _temp: tempfile::TempDir,
        store: JobStore,
        path: PathBuf,
        id: String,
    }
    impl Fixture {
        fn new(long: bool) -> Self {
            let parent =
                PathBuf::from(std::env::var_os("TMPDIR").expect("QA supplies disk-backed TMPDIR"));
            assert!(
                parent.is_absolute()
                    && !parent.starts_with("/tmp")
                    && !parent.starts_with("/dev/shm")
            );
            let temp = tempfile::tempdir_in(parent).unwrap();
            let base = if long {
                temp.path().join("long".repeat(40))
            } else {
                temp.path().to_owned()
            };
            let store = JobStore::from_root(&base.join("coven/jobs")).unwrap();
            let path = store.allocate().unwrap();
            let id = path.file_name().unwrap().to_str().unwrap().to_owned();
            Self {
                _temp: temp,
                store,
                path,
                id,
            }
        }
        fn owner(&self) -> Owner {
            Owner::bind(self.store.open_job(&self.id).unwrap().directory, &self.id).unwrap()
        }
        fn record(&self, name: &str, status: &str, reg: Value) {
            let value = json!({"schema_version":1,"task_verification":"not_performed","workspace":"/inert/not/opened",
                "job_directory":self.path,"created_at_unix_seconds":1,"status":status,"control":reg,
                "lineage":{"job_id":self.id},"pid":2147483647,"process":{"pid":1}});
            fs::write(self.path.join(name), serde_json::to_vec(&value).unwrap()).unwrap();
        }
        fn connection(&self) -> Connection {
            let directory = self.store.open_job(&self.id).unwrap().directory;
            let stream = UnixStream::connect(format!(
                "/proc/self/fd/{}/control.sock",
                directory.as_raw_fd()
            ))
            .unwrap();
            stream.set_nonblocking(true).unwrap();
            Connection::new(stream.into())
        }
    }

    #[test]
    fn removal_requires_absent_endpoint_and_closed_supported_registration() {
        let f = Fixture::new(false);
        let directory = f.store.open_job(&f.id).unwrap().directory;
        let supported = json!({"contract":CONTRACT,"job_id":f.id,
            "instance_id":"a".repeat(32),"endpoint":"control.sock"});
        for record in [
            json!({}),
            json!({"control":null}),
            json!({"control":supported}),
        ] {
            assert_eq!(removal_admission(&directory, &record, &f.id), Ok(()));
        }
        for control in [
            json!(false),
            json!({}),
            json!({"invalid":true}),
            json!({"contract":CONTRACT,"job_id":f.id,"instance_id":"a".repeat(32),"endpoint":"other"}),
        ] {
            assert_eq!(
                removal_admission(&directory, &json!({"control":control}), &f.id),
                Err("job_remove_control_registration_invalid")
            );
        }
        assert!(!f.path.join("control.sock").exists());
    }

    #[test]
    fn removal_refuses_every_endpoint_entry_without_connecting() {
        for kind in ["file", "directory", "symlink", "fifo", "socket"] {
            let f = Fixture::new(false);
            let directory = f.store.open_job(&f.id).unwrap().directory;
            let path = f.path.join("control.sock");
            let _listener = match kind {
                "file" => {
                    fs::write(&path, b"stale").unwrap();
                    None
                }
                "directory" => {
                    fs::create_dir(&path).unwrap();
                    None
                }
                "symlink" => {
                    symlink("missing", &path).unwrap();
                    None
                }
                "fifo" => {
                    assert_eq!(
                        unsafe {
                            libc::mkfifoat(directory.as_raw_fd(), c"control.sock".as_ptr(), 0o600)
                        },
                        0
                    );
                    None
                }
                _ => Some(
                    std::os::unix::net::UnixListener::bind(format!(
                        "/proc/self/fd/{}/control.sock",
                        directory.as_raw_fd()
                    ))
                    .unwrap(),
                ),
            };
            assert_eq!(
                removal_admission(&directory, &json!({}), &f.id),
                Err("job_remove_control_endpoint_present"),
                "{kind}"
            );
        }
    }

    #[test]
    fn removal_refuses_finalizing_owner_until_its_endpoint_is_unlinked() {
        let f = Fixture::new(false);
        let mut owner = f.owner();
        let record = json!({"control":owner.registration()});
        let directory = f.store.open_job(&f.id).unwrap().directory;
        owner.ready();
        owner.begin_finalizing();
        assert_eq!(
            removal_admission(&directory, &record, &f.id),
            Err("job_remove_control_endpoint_present")
        );
        drop(owner);
        assert_eq!(removal_admission(&directory, &record, &f.id), Ok(()));
    }
    struct Server {
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }
    impl Server {
        fn new(mut owner: Owner) -> Self {
            owner.ready();
            let stop = Arc::new(AtomicBool::new(false));
            let signal = stop.clone();
            let thread = std::thread::spawn(move || {
                let end = Instant::now() + Duration::from_secs(3);
                while !signal.load(Ordering::Relaxed) && Instant::now() < end {
                    owner.poll(false);
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
            Self {
                stop,
                thread: Some(thread),
            }
        }
    }
    impl Drop for Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            self.thread.take().unwrap().join().unwrap();
        }
    }
    fn request(owner: &Owner, op: &str) -> Value {
        json!({"contract":CONTRACT,"job_id":owner.registration["job_id"],"instance_id":owner.registration["instance_id"],
            "op":op,"challenge":"0123456789abcdef0123456789abcdef"})
    }

    #[test]
    fn registration_is_static_closed_and_small() {
        let f = Fixture::new(false);
        let mut owner = f.owner();
        let reg = owner.registration();
        owner.ready();
        owner.poll(true);
        owner.begin_finalizing();
        assert_eq!(reg, owner.registration());
        assert_eq!(registration(&reg, &f.id), reg);
        assert!(serde_json::to_vec(&reg).unwrap().len() < 512);
        for (key, value) in [
            ("endpoint", json!("/other")),
            ("job_id", json!("job-other")),
            ("instance_id", json!(false)),
            ("pid", json!(1)),
        ] {
            let mut bad = reg.clone();
            bad[key] = value;
            assert_eq!(registration(&bad, &f.id), json!({"invalid":true}));
        }
    }

    #[test]
    fn state_receipts_are_sticky_and_finalizing_irreversible() {
        let f = Fixture::new(false);
        let mut owner = f.owner();
        let request = request(&owner, "cancel");
        assert!(owner.reply(&request).is_err());
        assert!(!owner.poll(false));
        owner.ready();
        assert_eq!(owner.reply(&request).unwrap()["outcome"], "requested");
        assert_eq!(
            owner.reply(&request).unwrap()["outcome"],
            "already_requested"
        );
        assert!(owner.poll(true));
        assert_eq!(
            owner.reply(&request).unwrap()["outcome"],
            "already_stopping"
        );
        owner.begin_finalizing();
        owner.ready();
        owner.poll(true);
        let reply = owner.reply(&request).unwrap();
        assert_eq!(reply["outcome"], "already_finishing");
        assert_eq!(reply["cancel_requested"], true);
    }

    #[test]
    fn external_stop_and_finalizing_never_invent_cancel() {
        let f = Fixture::new(false);
        for finalizing in [false, true] {
            let mut owner = f.owner();
            owner.ready();
            if finalizing {
                owner.begin_finalizing();
            } else {
                owner.poll(true);
            }
            let reply = owner.reply(&request(&owner, "cancel")).unwrap();
            assert_eq!(reply["cancel_requested"], false);
            assert!(!owner.poll(false));
        }
    }

    #[test]
    fn request_wrong_association_types_and_unknown_keys_do_not_cancel() {
        let f = Fixture::new(false);
        let mut owner = f.owner();
        owner.ready();
        for (key, value) in [
            ("job_id", json!("job-other")),
            ("instance_id", json!("0".repeat(32))),
            ("challenge", json!(null)),
            ("op", json!("kill")),
            ("contract", json!("other")),
            ("pid", json!(1)),
        ] {
            let mut bad = request(&owner, "cancel");
            bad[key] = value;
            assert!(owner.reply(&bad).is_err());
            assert!(!owner.accepted);
        }
    }

    #[test]
    fn response_truth_table_rejects_false_receipts() {
        for (phase, outcome, accepted, valid) in [
            ("running", "requested", true, true),
            ("running", "requested", false, false),
            ("stopping", "requested", true, false),
            ("stopping", "already_stopping", false, true),
            ("finalizing", "already_finishing", false, true),
            ("running", "already_finishing", true, false),
            ("starting", "status", false, false),
            ("running", "status", false, true),
        ] {
            let value = json!({"phase":phase,"outcome":outcome,"cancel_requested":accepted});
            assert_eq!(
                valid_response(
                    &value,
                    if outcome == "status" {
                        "status"
                    } else {
                        "cancel"
                    }
                ),
                valid
            );
        }
    }

    #[test]
    fn uid_checker_is_bilateral_without_setuid() {
        let uid = unsafe { libc::geteuid() };
        assert!(uid_matches(uid));
        assert!(!uid_matches(uid.wrapping_add(1)));
    }

    #[test]
    fn long_paths_live_status_and_idempotent_cancel_use_fd_endpoints() {
        let f = Fixture::new(true);
        assert!(f.path.as_os_str().len() > 108);
        let owner = f.owner();
        let reg = owner.registration();
        f.record("running.json", "running", reg);
        let _server = Server::new(owner);
        let status = status(&f.store, &f.id, Duration::from_secs(1)).unwrap();
        assert_eq!(status["live_owner_phase"], "running");
        assert_eq!(status["owner_state"], "confirmed");
        for outcome in ["requested", "already_requested"] {
            let receipt = cancel(&f.store, &f.id, Duration::from_secs(1)).unwrap();
            assert_eq!(receipt["outcome"], outcome);
            assert_eq!(receipt["cancel_requested"], true);
            assert_eq!(receipt["termination_confirmed"], false);
            assert_eq!(receipt["remote_cancellation_confirmed"], false);
        }
    }

    #[test]
    fn bad_final_record_does_not_block_live_cancel() {
        let f = Fixture::new(false);
        let owner = f.owner();
        f.record("running.json", "running", owner.registration());
        fs::write(f.path.join("result.json"), b"{broken").unwrap();
        let _server = Server::new(owner);
        let receipt = cancel(&f.store, &f.id, Duration::from_secs(1)).unwrap();
        assert_eq!(receipt["outcome"], "requested");
        assert_eq!(
            receipt["inspection"]["metadata_diagnostic"],
            "job_result_unavailable"
        );
    }

    #[test]
    fn terminal_cache_is_only_fallback_after_actual_owner_probe() {
        let f = Fixture::new(false);
        let owner = f.owner();
        f.record("running.json", "running", owner.registration());
        f.record("result.json", "process_succeeded", Value::Null);
        let server = Server::new(owner);
        assert_eq!(
            cancel(&f.store, &f.id, Duration::from_secs(1)).unwrap()["outcome"],
            "requested"
        );
        drop(server);
        let cached = cancel(&f.store, &f.id, Duration::from_millis(20)).unwrap();
        assert_eq!(cached["outcome"], "already_recorded_terminal");
        assert_eq!(cached["cancel_requested"], false);
        assert_eq!(cached["termination_confirmed"], false);
    }

    #[test]
    fn legacy_terminal_records_and_metadata_pids_never_authorize_actions() {
        let f = Fixture::new(false);
        f.record("result.json", "not_completed", Value::Null);
        let receipt = cancel(&f.store, &f.id, Duration::from_millis(20)).unwrap();
        assert_eq!(receipt["outcome"], "already_recorded_terminal");
        assert_eq!(receipt["inspection"]["suggested_exit_code"], 0);
        assert!(!f.path.join("control.sock").exists());
        assert_eq!(receipt["cancel_requested"], false);
    }

    #[test]
    fn stale_socket_and_unready_owner_are_unconfirmed_not_dead() {
        let f = Fixture::new(false);
        let mut owner = f.owner();
        f.record("running.json", "running", owner.registration());
        let receipt = cancel(&f.store, &f.id, Duration::from_millis(10)).unwrap();
        assert_eq!(receipt["outcome"], "owner_unconfirmed");
        assert!(!owner.poll(false));
        assert!(owner.clients.is_empty());
        // Represent a crashed owner by closing the listener without deleting its node.
        owner.listener.take();
        assert!(f.path.join("control.sock").exists());
        let receipt = cancel(&f.store, &f.id, Duration::from_millis(10)).unwrap();
        assert_eq!(receipt["effective_status"], "interrupted_or_unknown");
        assert_eq!(receipt["inspection"]["suggested_exit_code"], 1);
        assert!(Owner::bind(f.store.open_job(&f.id).unwrap().directory, &f.id).is_err());
    }

    #[test]
    fn existing_regular_symlink_fifo_and_socket_are_never_unlinked_by_bind() {
        let f = Fixture::new(false);
        let path = f.path.join("control.sock");
        for kind in 0..3 {
            match kind {
                0 => fs::write(&path, b"untouched").unwrap(),
                1 => symlink("missing", &path).unwrap(),
                _ => {
                    let directory = f.store.open_job(&f.id).unwrap().directory;
                    assert_eq!(
                        unsafe {
                            libc::mkfifoat(directory.as_raw_fd(), c"control.sock".as_ptr(), 0o600)
                        },
                        0
                    );
                }
            }
            assert!(Owner::bind(f.store.open_job(&f.id).unwrap().directory, &f.id).is_err());
            assert!(fs::symlink_metadata(&path).is_ok());
            fs::remove_file(&path).unwrap();
        }
        let _owner = f.owner();
        assert!(Owner::bind(f.store.open_job(&f.id).unwrap().directory, &f.id).is_err());
    }

    #[test]
    fn drop_only_removes_its_own_socket_identity() {
        let f = Fixture::new(false);
        drop(f.owner());
        assert!(!f.path.join("control.sock").exists());
        let owner = f.owner();
        fs::rename(f.path.join("control.sock"), f.path.join("old.sock")).unwrap();
        let replacement = f.owner();
        drop(owner);
        assert!(f.path.join("control.sock").exists());
        drop(replacement);
        assert!(f.path.join("old.sock").exists());
        let owner = f.owner();
        fs::remove_file(f.path.join("control.sock")).unwrap();
        fs::write(f.path.join("control.sock"), b"replacement").unwrap();
        drop(owner);
        assert_eq!(
            fs::read(f.path.join("control.sock")).unwrap(),
            b"replacement"
        );
        fs::remove_file(f.path.join("control.sock")).unwrap();
        let owner = f.owner();
        fs::remove_file(f.path.join("control.sock")).unwrap();
        symlink("untouched-target", f.path.join("control.sock")).unwrap();
        drop(owner);
        assert_eq!(
            fs::read_link(f.path.join("control.sock")).unwrap(),
            PathBuf::from("untouched-target")
        );
    }

    #[test]
    fn malformed_duplicate_oversized_frames_cannot_latch_cancel() {
        let f = Fixture::new(false);
        let mut owner = f.owner();
        owner.ready();
        let malformed = [
            frame(&json!({"op":"cancel"})).unwrap(),
            [((CAP + 1) as u32).to_be_bytes().as_slice(), b"x"].concat(),
            [5u32.to_be_bytes().as_slice(), b"{oops"].concat(),
            [13u32.to_be_bytes().as_slice(), br#"{"a":1,"a":2}"#].concat(),
        ];
        for bytes in malformed {
            let client = f.connection();
            let mut stream = UnixStream::from(client.fd);
            stream.write_all(&bytes).unwrap();
            owner.poll(false);
            owner.poll(false);
            assert!(!owner.accepted);
        }
    }

    #[test]
    fn stalled_clients_have_absolute_expiry_and_bounded_slots() {
        let f = Fixture::new(false);
        let mut owner = f.owner();
        owner.ready();
        let clients: Vec<_> = (0..CLIENTS).map(|_| f.connection()).collect();
        owner.poll(false);
        assert_eq!(owner.clients.len(), CLIENTS);
        // Force expiration as an inert clock fixture, without a wall-clock sleep.
        for client in &mut owner.clients {
            client.expires = Instant::now();
        }
        assert!(!owner.poll(false));
        assert!(owner.clients.is_empty());
        drop(clients);
    }

    #[test]
    fn backlog_saturation_is_nonblocking_and_zero_budget_never_sends() {
        let f = Fixture::new(false);
        let owner = f.owner();
        let reg = owner.registration();
        let mut held = Vec::new();
        let directory = f.store.open_job(&f.id).unwrap().directory;
        let address = address(&directory);
        let mut saturated = false;
        for _ in 0..32 {
            let fd = socket().unwrap();
            if unsafe {
                libc::connect(
                    fd.as_raw_fd(),
                    (&address as *const libc::sockaddr_un).cast(),
                    size_of::<libc::sockaddr_un>() as _,
                )
            } != 0
            {
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::EAGAIN)
                );
                saturated = true;
                break;
            }
            held.push(fd);
        }
        assert!(saturated);
        assert!(
            exchange(
                &directory,
                &reg,
                "cancel",
                Instant::now() + Duration::from_millis(10)
            )
            .is_err()
        );
        assert!(exchange(&directory, &reg, "cancel", Instant::now()).is_err());
    }

    #[test]
    fn response_challenge_mismatch_is_unconfirmed() {
        let f = Fixture::new(false);
        let owner = f.owner();
        let reg = owner.registration();
        let directory = f.store.open_job(&f.id).unwrap().directory;
        std::thread::scope(|scope| {
            let client = scope.spawn(|| {
                exchange(
                    &directory,
                    &reg,
                    "cancel",
                    Instant::now() + Duration::from_millis(500),
                )
            });
            let end = Instant::now() + Duration::from_millis(500);
            let mut accepted = None;
            while Instant::now() < end {
                let fd = unsafe {
                    libc::accept4(
                        owner.listener.as_ref().unwrap().as_raw_fd(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                    )
                };
                if fd >= 0 {
                    accepted = Some(Connection::new(unsafe { OwnedFd::from_raw_fd(fd) }));
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if let Some(mut connection) = accepted {
                while Instant::now() < end {
                    if let Ok(Some(mut request)) = connection.receive() {
                        request["challenge"] = json!("f".repeat(32));
                        request["phase"] = json!("running");
                        request["outcome"] = json!("requested");
                        request["cancel_requested"] = json!(true);
                        connection.output = frame(&request).unwrap();
                        let _ = connection.send();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            assert!(client.join().unwrap().is_err());
        });
    }

    #[test]
    fn list_probes_selected_rows_only_and_keeps_recorded_fields() {
        let f = Fixture::new(false);
        let owner = f.owner();
        f.record("result.json", "running", owner.registration());
        let _server = Server::new(owner);
        let listed = f.store.list(1).unwrap();
        let row = &listed["jobs"][0];
        assert_eq!(row["status"], "recorded_running");
        assert_eq!(row["recorded_status"], "running");
        assert_eq!(row["effective_status"], "running");
        assert_eq!(row["owner"]["owner_state"], "confirmed");
        assert_eq!(listed["probe_stats"]["probed"], 1);
        assert!(serde_json::to_vec_pretty(&listed).unwrap().len() + 1 <= RECORD_CAP);
    }

    #[test]
    fn list_probe_count_and_aggregate_budget_do_not_damage_metadata_health() {
        let f = Fixture::new(false);
        f.record("result.json", "not_completed", Value::Null);
        for _ in 0..12 {
            let path = f.store.allocate().unwrap();
            let id = path.file_name().unwrap().to_str().unwrap();
            let reg = json!({"contract":CONTRACT,"job_id":id,"instance_id":"0".repeat(32),"endpoint":"control.sock"});
            let value = json!({"schema_version":1,"task_verification":"not_performed","workspace":"/inert",
                "job_directory":path,"created_at_unix_seconds":1,"status":"running","control":reg});
            fs::write(
                path.join("result.json"),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let listed = f.store.list(256).unwrap();
        assert_eq!(listed["probe_stats"]["probed"], 8);
        assert_eq!(listed["probe_stats"]["confirmed"], 0);
        assert_eq!(listed["inspection"]["suggested_exit_code"], 0);
        assert_eq!(listed["probe_stats"]["eligible"], 12);
        assert_eq!(listed["limits"]["aggregate_probe_milliseconds"], 250);
        for row in listed["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["recorded_status"] == "running")
        {
            assert_eq!(row["status"], "recorded_running");
            assert_eq!(row["effective_status"], "interrupted_or_unknown");
        }
    }

    #[test]
    fn invalid_ids_and_missing_records_are_static_errors() {
        let f = Fixture::new(false);
        assert_eq!(
            cancel(&f.store, "../escape", Duration::ZERO)
                .unwrap_err()
                .code(),
            "job_id_invalid"
        );
        // Expired admission cannot read history unfenced; static record
        // validation still reports missing records with a live read budget.
        assert!(status(&f.store, &f.id, Duration::ZERO).is_err());
        assert_eq!(
            status(&f.store, &f.id, Duration::from_secs(1))
                .unwrap_err()
                .code(),
            "job_record_unavailable"
        );
    }

    #[test]
    fn known_terminal_cache_requires_matching_schema_and_kind() {
        let f = Fixture::new(false);
        for state in [
            "managed_completed",
            "managed_partial",
            "managed_cancelled",
            "managed_timed_out",
        ] {
            let mut value = json!({"schema_version":1,"task_verification":"not_performed",
                "workspace":"/inert","job_directory":f.path,"created_at_unix_seconds":1,
                "record_kind":"managed_run","workflow":{"workers":2},"status":state});
            assert_eq!(f.store.recorded_status(&f.id, &value).unwrap(), state);
            value["schema_version"] = json!(2);
            assert!(f.store.recorded_status(&f.id, &value).is_err());
            value["schema_version"] = json!(1);
            value["record_kind"] = json!("unknown");
            assert!(f.store.recorded_status(&f.id, &value).is_err());
        }
    }

    #[test]
    fn accepted_cancel_survives_lost_ack_without_retry_or_termination_claim() {
        let f = Fixture::new(false);
        let mut owner = f.owner();
        owner.ready();
        let mut client = f.connection();
        client.output = frame(&request(&owner, "cancel")).unwrap();
        assert!(client.send().unwrap());
        drop(client);
        assert!(owner.poll(false));
        let lost_receipt = envelope(
            &f.id,
            Some("running"),
            None,
            Some("job_control_unconfirmed"),
            true,
        );
        assert_eq!(lost_receipt["outcome"], "owner_unconfirmed");
        assert_eq!(lost_receipt["cancel_requested"], false);
        assert_eq!(lost_receipt["inspection"]["suggested_exit_code"], 1);
    }

    #[test]
    fn aggregate_list_deadline_leaves_stalled_owners_not_probed() {
        let f = Fixture::new(false);
        f.record("result.json", "not_completed", Value::Null);
        let mut owners = Vec::new();
        for _ in 0..12 {
            let path = f.store.allocate().unwrap();
            let id = path.file_name().unwrap().to_str().unwrap();
            let owner = Owner::bind(f.store.open_job(id).unwrap().directory, id).unwrap();
            let value = json!({"schema_version":1,"task_verification":"not_performed","workspace":"/inert",
                "job_directory":path,"created_at_unix_seconds":1,"status":"running","control":owner.registration()});
            fs::write(
                path.join("result.json"),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
            owners.push(owner);
        }
        let listed = f.store.list(256).unwrap();
        assert!(listed["probe_stats"]["probed"].as_u64().unwrap() <= 8);
        assert!(
            listed["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["owner"]["reason"] == "budget")
        );
        assert_eq!(listed["inspection"]["suggested_exit_code"], 0);
        assert!(
            owners
                .iter()
                .all(|owner| !owner.accepted && owner.clients.is_empty())
        );
    }
}
