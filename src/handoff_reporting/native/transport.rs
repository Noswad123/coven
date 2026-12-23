//! One connection, one framed request, no retry. All calls are outside K/J locks.
use super::*;
use n::{WireData, wire::*};
use std::{
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            fs::{FileTypeExt, MetadataExt},
            net::UnixStream,
        },
    },
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const MAX_WIRE: usize = 512 * 1024;
const SLICE: Duration = Duration::from_millis(10);

fn nonblocking_socket() -> Result<OwnedFd> {
    // Keep atomic descriptor setup on Linux. Darwin does not accept these
    // socket-type flags; its fallback must finish before connect can run.
    #[cfg(target_os = "linux")]
    let kind = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let kind = libc::SOCK_STREAM;
    // SAFETY: socket has no borrowed pointers.
    let raw = unsafe { libc::socket(libc::AF_UNIX, kind, 0) };
    require(raw >= 0, "native_reporting_socket")?;
    // SAFETY: raw is a newly owned, valid descriptor. Adopt it before any
    // fallible configuration so every failure closes it.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    #[cfg(not(target_os = "linux"))]
    let fd = configure_socket(fd, |raw, command, value| {
        // SAFETY: raw remains owned; each command takes an integer argument.
        unsafe { libc::fcntl(raw, command, value) }
    })?;
    Ok(fd)
}

// The fallback is exercised on Linux too, including each failure exit. Unlike
// Linux's socket flags, fcntl cannot make close-on-exec atomic with creation on
// macOS: a concurrent fork/exec can inherit it during setup. Keep it private
// until configuration succeeds, as with the other Unix socket/pipe fallbacks.
#[cfg(any(not(target_os = "linux"), test))]
fn configure_socket(
    fd: OwnedFd,
    mut fcntl: impl FnMut(std::os::fd::RawFd, libc::c_int, libc::c_int) -> libc::c_int,
) -> Result<OwnedFd> {
    let raw = fd.as_raw_fd();
    let descriptor_flags = fcntl(raw, libc::F_GETFD, 0);
    require(descriptor_flags >= 0, "native_reporting_socket")?;
    require(
        fcntl(raw, libc::F_SETFD, descriptor_flags | libc::FD_CLOEXEC) >= 0,
        "native_reporting_socket",
    )?;
    let status_flags = fcntl(raw, libc::F_GETFL, 0);
    require(status_flags >= 0, "native_reporting_socket")?;
    require(
        fcntl(raw, libc::F_SETFL, status_flags | libc::O_NONBLOCK) >= 0,
        "native_reporting_socket",
    )?;
    Ok(fd)
}

use crate::coordination::native::authority_domain::AssociationPin;

/// Direct channel consumers and K-backed reporting are explicit, separate
/// entries. A missing budget never removes the mandatory K scope.
#[derive(Clone, Copy)]
enum ChannelCallbacks<'a> {
    Direct,
    Scoped {
        domain: &'a AssociationPin,
        budget: Option<&'a CallBudget>,
    },
}
impl ChannelCallbacks<'_> {
    fn check(self) -> Result<()> {
        if let Self::Scoped { domain, budget } = self {
            crate::scope_guard::ScopePin::check(domain)?;
            if let Some(budget) = budget {
                budget.check()?;
            }
        }
        Ok(())
    }
    fn call<T>(self, callback: impl FnOnce() -> Result<T>) -> Result<T> {
        self.check()?;
        let result = match self {
            Self::Direct => callback(),
            Self::Scoped { domain, .. } => domain.callback(|| {
                self.check()?;
                let result = callback();
                self.check()?;
                result
            }),
        };
        self.check()?;
        result
    }
    fn clock<T>(self, callback: impl FnOnce() -> Result<T>) -> Result<T> {
        self.check()?;
        let result = match self {
            Self::Direct => callback(),
            Self::Scoped { domain, .. } => domain.clock(|| {
                self.check()?;
                let result = callback();
                self.check()?;
                result
            }),
        };
        self.check()?;
        result
    }
}

/// A stop gate is irrevocable, shared with the owner, and checked around every
/// potentially waiting operation. No worker thread or async task is detached.
pub(super) struct CallBudget {
    deadline: Instant,
    stopped: Arc<AtomicBool>,
}
impl CallBudget {
    pub(super) fn guard(&self, root: &Path) -> Result<crate::storage::WorkspaceGuard> {
        loop {
            self.check()?;
            match crate::storage::WorkspaceGuard::existing(root, Duration::ZERO) {
                Ok(guard) => {
                    self.check()?;
                    return Ok(guard);
                }
                Err(error) if error.code() == "workspace_lock_busy" => self.pause()?,
                Err(error) => return Err(error),
            }
        }
    }
    fn pause(&self) -> Result<()> {
        self.check()?;
        std::thread::sleep(
            self.deadline
                .saturating_duration_since(Instant::now())
                .min(SLICE),
        );
        self.check()
    }
    pub(super) fn new(deadline: Instant, stopped: Arc<AtomicBool>) -> Result<Self> {
        let now = Instant::now();
        require(deadline > now, "native_reporting_deadline")?;
        Ok(Self {
            deadline: deadline.min(now + Duration::from_secs(5)),
            stopped,
        })
    }
    pub(super) fn check(&self) -> Result<()> {
        require(
            !self.stopped.load(Ordering::Acquire),
            "native_reporting_cancelled",
        )?;
        require(Instant::now() < self.deadline, "native_reporting_deadline")
    }
    fn wait(&self, stream: &UnixStream, events: i16) -> Result<()> {
        loop {
            self.check()?;
            let remaining = self
                .deadline
                .saturating_duration_since(Instant::now())
                .min(SLICE);
            let mut fd = libc::pollfd {
                fd: stream.as_raw_fd(),
                events,
                revents: 0,
            };
            let ms = remaining.as_millis().max(1) as i32;
            // SAFETY: one initialized pollfd, owned descriptor, bounded timeout.
            let ready = unsafe { libc::poll(&mut fd, 1, ms) };
            self.check()?;
            if ready < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(crate::Error("native_reporting_poll"));
            }
            if ready > 0 {
                require(
                    fd.revents & libc::POLLNVAL == 0,
                    "native_reporting_socket_closed",
                )?;
                return Ok(());
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Identity {
    pub device: u64,
    pub inode: u64,
}
fn identity(metadata: &std::fs::Metadata) -> Identity {
    Identity {
        device: metadata.dev(),
        inode: metadata.ino(),
    }
}
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Origin {
    Controlled,
    OperatorNative,
}

/// Source enrollment and host authorization are private cooperating-host seams,
/// not actor strings, PID ancestry, wire refs or public plugin implementations.
pub(super) trait ChannelHost {
    /// Coupled to the immutable selected profile/channel and installed grant.
    /// Every change/revocation closes its private latch before returning.
    fn release_snapshot(&self) -> Result<super::release::ReleaseSnapshot> {
        Err(crate::Error("native_reporting_source_unqualified"))
    }
    /// Reads retained native source records, not the socket DTOs. Default-deny
    /// until a selected source adapter attests its immutable native provenance.
    fn delivery_source(
        &self,
        _selection: &ChannelSelection,
        _selector: &Selector,
    ) -> Result<DeliverySource> {
        Err(crate::Error("native_reporting_source_unqualified"))
    }
    fn now_unix_ms(&self) -> Result<u64>;
    fn consent(&self, _receive: &Receive) -> Result<&ConsentRecord> {
        Err(crate::Error("native_reporting_consent_unavailable"))
    }
    fn read_authority(&self, _selector: &Selector) -> Result<&ReadAuthority> {
        Err(crate::Error("native_reporting_read_unavailable"))
    }
    fn current(&self, selection: &ChannelSelection, now: u64) -> Result<()>;
    fn authorize_receive(
        &self,
        selection: &ChannelSelection,
        receive: &Receive,
        consent: &ConsentRecord,
        now: u64,
    ) -> Result<()>;
    fn authorize_read(
        &self,
        selection: &ChannelSelection,
        selector: &Selector,
        authority: &ReadAuthority,
        now: u64,
    ) -> Result<()>;
    fn approve_source(&self, _selection: &ChannelSelection) -> Result<()> {
        Err(crate::Error("native_reporting_source_unqualified"))
    }
}

pub(super) struct DeliverySource {
    pub receipt: n::wire::Receipt,
    pub status: Option<n::wire::Status>,
    pub request_message: NativeRequestMessage,
    pub summary_message: Option<NativeSummaryMessage>,
    pub event_range: EventRange,
    pub events: [DeliveryEvent; 2],
}
pub(super) struct DeliveryEvent {
    pub aggregate_id: String,
    pub sequence: u64,
    pub payload: serde_json::Value,
}

pub(super) struct ChannelSelection {
    pub destination: Destination,
    pub configuration: Configuration,
    pub connection: ConnectionDescriptor,
    pub profile_ref: ExactRef,
    pub directory_identity: Identity,
    pub socket_identity: Identity,
    pub peer_uid: u32,
    pub peer_gid: u32,
    pub origin: Origin,
}
/// No Clone/Deserialize and no JSON constructor. Source approval is mandatory,
/// independent of shape validation. OperatorNative enrollment is not installed.
pub(super) struct SelectedChannel {
    selection: ChannelSelection,
    host: Box<dyn ChannelHost>,
    identity: [u8; 32],
}
pub(super) struct ReceiveRelease {
    live: super::release::ReleaseSnapshot,
    consent: ConsentRecord,
    channel_identity: [u8; 32],
}
impl ReceiveRelease {
    fn check(&self, channel: &SelectedChannel, receive: &Receive) -> Result<u64> {
        self.check_with(channel, receive, ChannelCallbacks::Direct)
    }
    pub(super) fn check_scoped(
        &self,
        channel: &SelectedChannel,
        receive: &Receive,
        domain: &AssociationPin,
        budget: &CallBudget,
    ) -> Result<u64> {
        self.check_with(
            channel,
            receive,
            ChannelCallbacks::Scoped {
                domain,
                budget: Some(budget),
            },
        )
    }
    fn check_with(
        &self,
        channel: &SelectedChannel,
        receive: &Receive,
        callbacks: ChannelCallbacks<'_>,
    ) -> Result<u64> {
        require(
            self.channel_identity == channel.identity,
            "owner_unavailable",
        )?;
        check_consent(
            receive,
            &self.consent,
            callbacks.clock(|| self.live.check())?,
        )?;
        let fresh = callbacks.clock(|| self.live.check())?;
        require(
            self.consent.grant.not_before_unix_ms <= fresh
                && fresh < self.consent.grant.expires_at_unix_ms,
            "native_reporting_consent_unavailable",
        )?;
        Ok(fresh)
    }
}
impl SelectedChannel {
    fn preflight_receive(&self, receive: &Receive) -> Result<()> {
        self.preflight_receive_with(receive, ChannelCallbacks::Direct)
    }
    pub(super) fn preflight_receive_scoped(
        &self,
        receive: &Receive,
        domain: &AssociationPin,
        budget: Option<&CallBudget>,
    ) -> Result<()> {
        self.preflight_receive_with(receive, ChannelCallbacks::Scoped { domain, budget })
    }
    fn preflight_receive_with(
        &self,
        receive: &Receive,
        callbacks: ChannelCallbacks<'_>,
    ) -> Result<()> {
        let request = n::wire::Request {
            version: 1,
            id: "00000000-0000-4000-8000-000000000001".into(),
            method: "handoff_receive".into(),
            params: Parameters::Receive(Box::new(receive.clone())),
        };
        n::encode_frame(&request)?;
        require(
            receive.destination == self.selection.destination,
            "binding_mismatch",
        )?;
        self.authorize_with(&request, callbacks)?;
        callbacks.check()?;
        self.paths()?;
        callbacks.check()
    }
    pub(super) fn provision(
        selection: ChannelSelection,
        host: Box<dyn ChannelHost>,
    ) -> Result<Self> {
        selection.destination.validate()?;
        selection.configuration.validate()?;
        selection.connection.validate()?;
        selection.profile_ref.validate()?;
        require(
            selection.origin != Origin::OperatorNative,
            "native_reporting_source_unqualified",
        )?;
        require(
            selection.destination.configuration_sha256
                == n_hash(n::DeliveryDomain::Configuration, &selection.configuration)?
                && selection.destination.connection_sha256
                    == n_hash(n::DeliveryDomain::Connection, &selection.connection)?
                && selection.connection.model_id == selection.configuration.model_id,
            "binding_mismatch",
        )?;
        host.approve_source(&selection)?;
        use ring::rand::SecureRandom;
        let mut identity = [0; 32];
        ring::rand::SystemRandom::new()
            .fill(&mut identity)
            .map_err(|_| crate::Error("owner_unavailable"))?;
        let channel = Self {
            selection,
            host,
            identity,
        };
        channel.paths()?;
        Ok(channel)
    }
    pub(super) fn selection(&self) -> &ChannelSelection {
        &self.selection
    }
    pub(super) fn identity(&self) -> [u8; 32] {
        self.identity
    }
    fn authorize(&self, request: &n::wire::Request) -> Result<()> {
        self.authorize_with(request, ChannelCallbacks::Direct)
    }
    fn authorize_with(
        &self,
        request: &n::wire::Request,
        callbacks: ChannelCallbacks<'_>,
    ) -> Result<()> {
        let now = callbacks.clock(|| self.host.now_unix_ms())?;
        require(now <= SAFE, "native_reporting_clock")?;
        callbacks.call(|| self.host.current(&self.selection, now))?;
        match &request.params {
            Parameters::Receive(r) => {
                let consent = callbacks.call(|| self.host.consent(r))?;
                check_consent(r, consent, now)?;
                callbacks.call(|| {
                    self.host
                        .authorize_receive(&self.selection, r, consent, now)
                })?;
                // Callback work can cross wall-clock expiry even when it succeeds.
                let fresh = callbacks.clock(|| self.host.now_unix_ms())?;
                check_consent(r, consent, fresh)?;
            }
            Parameters::Selector(s) => {
                let authority = callbacks.call(|| self.host.read_authority(s))?;
                authority.validate()?;
                require(
                    authority.not_before_unix_ms <= now
                        && now < authority.expires_at_unix_ms
                        && authority.receiver_id == s.receiver_id
                        && authority.delivery_key == s.delivery_key
                        && authority.binding_sha256 == s.expected_binding_sha256
                        && s.read_authorization_ref
                            == n::reference(
                                n::Domain::Delivery(n::DeliveryDomain::ReadAuthority),
                                &serde_json::to_value(authority)?,
                                &authority.read_id,
                            )?,
                    "native_reporting_read_unavailable",
                )?;
                callbacks.call(|| self.host.authorize_read(&self.selection, s, authority, now))?;
            }
        }
        callbacks.check()
    }
    fn paths(&self) -> Result<PathBuf> {
        let s = &self.selection;
        let directory = Path::new(&s.destination.directory);
        let socket = Path::new(&s.destination.socket);
        require(
            socket.as_os_str().as_encoded_bytes().len() <= 100,
            "native_reporting_socket_path",
        )?;
        for path in [directory, socket] {
            require(path.is_absolute(), "native_reporting_socket_path")?;
            let mut selected = PathBuf::new();
            for component in path.components() {
                require(
                    matches!(component, Component::RootDir | Component::Normal(_)),
                    "native_reporting_socket_path",
                )?;
                selected.push(component);
                let metadata = std::fs::symlink_metadata(&selected)?;
                require(
                    !metadata.file_type().is_symlink(),
                    "native_reporting_socket_path",
                )?;
                if selected != socket {
                    require(metadata.is_dir(), "native_reporting_socket_path")?;
                }
            }
            require(path.canonicalize()? == path, "native_reporting_socket_path")?;
        }
        let d = std::fs::symlink_metadata(directory)?;
        let p = std::fs::symlink_metadata(socket)?;
        let parent = std::fs::symlink_metadata(
            socket
                .parent()
                .ok_or(crate::Error("native_reporting_socket_path"))?,
        )?;
        require(
            parent.mode() & 0o077 == 0
                && parent.uid() == s.peer_uid
                && p.mode() & 0o077 == 0
                && p.file_type().is_socket()
                && p.uid() == s.peer_uid
                && identity(&d) == s.directory_identity
                && identity(&p) == s.socket_identity
                && d.dev().to_string() == s.destination.directory_device
                && d.ino().to_string() == s.destination.directory_inode
                && p.dev().to_string() == s.destination.socket_device
                && p.ino().to_string() == s.destination.socket_inode,
            "native_reporting_socket_identity",
        )?;
        Ok(socket.to_owned())
    }
    fn connect(&self, budget: &CallBudget) -> Result<UnixStream> {
        budget.check()?;
        let path = self.paths()?;
        let fd = nonblocking_socket()?;
        // SAFETY: all-zero sockaddr_un is valid before fields are assigned.
        let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        address.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let path = path.as_os_str().as_encoded_bytes();
        require(
            path.len() < address.sun_path.len(),
            "native_reporting_socket_path",
        )?;
        for (target, byte) in address.sun_path.iter_mut().zip(path) {
            *target = *byte as libc::c_char;
        }
        budget.check()?;
        // SAFETY: address is initialized; size covers this sockaddr_un only.
        let connected = unsafe {
            libc::connect(
                fd.as_raw_fd(),
                (&address as *const libc::sockaddr_un).cast(),
                std::mem::size_of_val(&address) as libc::socklen_t,
            )
        };
        let stream = UnixStream::from(fd);
        if connected != 0 {
            let error = std::io::Error::last_os_error();
            require(
                error.raw_os_error() == Some(libc::EINPROGRESS),
                "native_reporting_connect",
            )?;
            budget.wait(&stream, libc::POLLOUT)?;
            require(stream.take_error()?.is_none(), "native_reporting_connect")?;
        }
        budget.check()?;
        self.paths()?;
        self.peer(&stream)?;
        Ok(stream)
    }
    #[cfg(target_os = "linux")]
    fn peer(&self, stream: &UnixStream) -> Result<()> {
        let mut credentials = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of_val(&credentials) as libc::socklen_t;
        // SAFETY: initialized output buffer and its exact writable length.
        let result = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut credentials as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        require(
            result == 0
                && len as usize == std::mem::size_of_val(&credentials)
                && credentials.uid == self.selection.peer_uid
                && credentials.gid == self.selection.peer_gid,
            "native_reporting_peer",
        )
    }
    #[cfg(not(target_os = "linux"))]
    fn peer(&self, _: &UnixStream) -> Result<()> {
        Err(crate::Error("native_reporting_peer_unsupported"))
    }

    /// Historical reads only; receive uses the separate owned-permit entry point.
    /// Accepts no raw bytes and calls the final gate after connect and callbacks,
    /// immediately before the first byte. No retry occurs after a partial write.
    fn exchange(
        &self,
        request: &n::wire::Request,
        budget: &CallBudget,
        final_gate: impl FnOnce() -> Result<()>,
    ) -> Result<n::wire::Reply> {
        require(
            matches!(request.params, Parameters::Selector(_)),
            "native_reporting_dispatch_unavailable",
        )?;
        self.exchange_inner(request, budget, |_| final_gate(), ChannelCallbacks::Direct)
    }
    fn exchange_scoped(
        &self,
        request: &n::wire::Request,
        budget: &CallBudget,
        domain: &AssociationPin,
    ) -> Result<n::wire::Reply> {
        require(
            matches!(request.params, Parameters::Selector(_)),
            "native_reporting_dispatch_unavailable",
        )?;
        self.exchange_inner(
            request,
            budget,
            |_| Ok(()),
            ChannelCallbacks::Scoped {
                domain,
                budget: Some(budget),
            },
        )
    }
    fn receive(
        &self,
        request: &n::wire::Request,
        budget: &CallBudget,
        permit: super::service::DispatchPermit,
        final_gate: impl FnOnce(
            super::service::DispatchPermit,
            &dyn Fn() -> Result<ReceiveRelease>,
        ) -> Result<()>,
    ) -> Result<n::wire::Reply> {
        self.receive_with(
            request,
            budget,
            permit,
            final_gate,
            ChannelCallbacks::Direct,
        )
    }
    pub(super) fn receive_scoped(
        &self,
        request: &n::wire::Request,
        budget: &CallBudget,
        permit: super::service::DispatchPermit,
        final_gate: impl FnOnce(
            super::service::DispatchPermit,
            &dyn Fn() -> Result<ReceiveRelease>,
        ) -> Result<()>,
        domain: &AssociationPin,
    ) -> Result<n::wire::Reply> {
        self.receive_with(
            request,
            budget,
            permit,
            final_gate,
            ChannelCallbacks::Scoped {
                domain,
                budget: Some(budget),
            },
        )
    }
    fn receive_with(
        &self,
        request: &n::wire::Request,
        budget: &CallBudget,
        permit: super::service::DispatchPermit,
        final_gate: impl FnOnce(
            super::service::DispatchPermit,
            &dyn Fn() -> Result<ReceiveRelease>,
        ) -> Result<()>,
        callbacks: ChannelCallbacks<'_>,
    ) -> Result<n::wire::Reply> {
        require(
            matches!(request.params, Parameters::Receive(_)),
            "binding_mismatch",
        )?;
        self.exchange_inner(
            request,
            budget,
            |stream| {
                final_gate(permit, &|| {
                    self.authorize_with(request, callbacks)?;
                    callbacks.check()?;
                    self.paths()?;
                    self.peer(stream)?;
                    budget.check()?;
                    let Parameters::Receive(receive) = &request.params else {
                        unreachable!()
                    };
                    let consent = callbacks.call(|| self.host.consent(receive))?.clone();
                    let live = callbacks.call(|| self.host.release_snapshot())?;
                    Ok(ReceiveRelease {
                        live,
                        consent,
                        channel_identity: self.identity,
                    })
                })
            },
            callbacks,
        )
    }
    fn exchange_inner(
        &self,
        request: &n::wire::Request,
        budget: &CallBudget,
        final_gate: impl FnOnce(&UnixStream) -> Result<()>,
        callbacks: ChannelCallbacks<'_>,
    ) -> Result<n::wire::Reply> {
        let bytes = n::encode_frame(request)?;
        require(bytes.len() <= MAX_WIRE, "native_reporting_wire_limit")?;
        budget.check()?;
        self.authorize_with(request, callbacks)?;
        budget.check()?;
        let mut stream = self.connect(budget)?;
        callbacks.check()?;
        self.authorize_with(request, callbacks)?;
        budget.check()?;
        require(
            request.params_binding(&self.selection.destination),
            "binding_mismatch",
        )?;
        self.paths()?;
        self.peer(&stream)?;
        final_gate(&stream)?;
        callbacks.check()?;
        budget.check()?;
        let mut sent = 0;
        while sent < bytes.len() {
            callbacks.check()?;
            budget.check()?;
            match stream.write(&bytes[sent..]) {
                Ok(0) => return Err(crate::Error("native_reporting_write")),
                Ok(n) => sent += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    budget.wait(&stream, libc::POLLOUT)?
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(crate::Error("native_reporting_write")),
            }
            budget.check()?;
        }
        let mut received = Vec::new();
        let mut block = [0u8; 8192];
        loop {
            callbacks.check()?;
            budget.check()?;
            match stream.read(&mut block) {
                Ok(0) => return Err(crate::Error("native_reporting_eof")),
                Ok(count) => {
                    require(
                        received.len() + count <= MAX_WIRE,
                        "native_reporting_wire_limit",
                    )?;
                    received.extend_from_slice(&block[..count]);
                    if received.contains(&b'\n') {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    budget.wait(&stream, libc::POLLIN)?
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(crate::Error("native_reporting_read")),
            }
            budget.check()?;
        }
        budget.check()?;
        let reply: n::wire::Reply = n::decode_frame(&received)?;
        n::check_exchange(request, &reply)?;
        require(
            reply.runtime_id == self.selection.destination.runtime_id,
            "binding_mismatch",
        )?;
        callbacks.check()?;
        self.paths()?;
        self.peer(&stream)?;
        self.authorize_with(request, callbacks)?;
        budget.check()?;
        Ok(reply)
    }

    fn read_evidence(
        &self,
        intent: &Intent,
        selector: &Selector,
        lookup_id: String,
        status_id: String,
        budget: &CallBudget,
    ) -> Result<Option<super::service::VerifiedDeliveryEvidence>> {
        self.read_evidence_with(
            intent,
            selector,
            lookup_id,
            status_id,
            budget,
            ChannelCallbacks::Direct,
        )
    }
    pub(super) fn read_evidence_scoped(
        &self,
        intent: &Intent,
        selector: &Selector,
        lookup_id: String,
        status_id: String,
        budget: &CallBudget,
        domain: &AssociationPin,
    ) -> Result<Option<super::service::VerifiedDeliveryEvidence>> {
        self.read_evidence_with(
            intent,
            selector,
            lookup_id,
            status_id,
            budget,
            ChannelCallbacks::Scoped {
                domain,
                budget: Some(budget),
            },
        )
    }
    fn read_evidence_with(
        &self,
        intent: &Intent,
        selector: &Selector,
        lookup_id: String,
        status_id: String,
        budget: &CallBudget,
        callbacks: ChannelCallbacks<'_>,
    ) -> Result<Option<super::service::VerifiedDeliveryEvidence>> {
        let lookup = n::wire::Request {
            version: 1,
            id: lookup_id,
            method: "handoff_lookup".into(),
            params: Parameters::Selector(selector.clone()),
        };
        let reply = match callbacks {
            ChannelCallbacks::Direct => self.exchange(&lookup, budget, || Ok(()))?,
            ChannelCallbacks::Scoped { domain, .. } => {
                self.exchange_scoped(&lookup, budget, domain)?
            }
        };
        let receipt = match reply.result.as_deref() {
            Some(Success::Lookup {
                receipt: Some(receipt),
                ..
            }) => receipt.as_ref().clone(),
            Some(Success::Lookup { outcome, .. }) if outcome == "not_found" => return Ok(None),
            _ => return Err(crate::Error("native_reporting_unknown")),
        };
        let status_request = n::wire::Request {
            version: 1,
            id: status_id,
            method: "handoff_status".into(),
            params: Parameters::Selector(selector.clone()),
        };
        let status_result = match callbacks {
            ChannelCallbacks::Direct => self.exchange(&status_request, budget, || Ok(())),
            ChannelCallbacks::Scoped { domain, .. } => {
                self.exchange_scoped(&status_request, budget, domain)
            }
        };
        callbacks.check()?;
        let status = match status_result {
            Ok(reply) => match reply.result.as_deref() {
                Some(Success::Status { status, .. }) => status.as_deref().cloned(),
                _ => None,
            },
            Err(_) => None,
        };
        self.verify_source(intent, selector, receipt, status, budget, callbacks)
            .map(Some)
    }
    fn verify_received(
        &self,
        intent: &Intent,
        selector: &Selector,
        reply: &n::wire::Reply,
        budget: &CallBudget,
    ) -> Result<super::service::VerifiedDeliveryEvidence> {
        self.verify_received_with(intent, selector, reply, budget, ChannelCallbacks::Direct)
    }
    pub(super) fn verify_received_scoped(
        &self,
        intent: &Intent,
        selector: &Selector,
        reply: &n::wire::Reply,
        budget: &CallBudget,
        domain: &AssociationPin,
    ) -> Result<super::service::VerifiedDeliveryEvidence> {
        self.verify_received_with(
            intent,
            selector,
            reply,
            budget,
            ChannelCallbacks::Scoped {
                domain,
                budget: Some(budget),
            },
        )
    }
    fn verify_received_with(
        &self,
        intent: &Intent,
        selector: &Selector,
        reply: &n::wire::Reply,
        budget: &CallBudget,
        callbacks: ChannelCallbacks<'_>,
    ) -> Result<super::service::VerifiedDeliveryEvidence> {
        callbacks.check()?;
        match reply.result.as_deref() {
            Some(Success::Received {
                receipt, status, ..
            }) => self.verify_source(
                intent,
                selector,
                receipt.as_ref().clone(),
                Some(status.as_ref().clone()),
                budget,
                callbacks,
            ),
            _ => Err(crate::Error("native_reporting_unknown")),
        }
    }
    fn verify_source(
        &self,
        intent: &Intent,
        selector: &Selector,
        receipt: n::wire::Receipt,
        status: Option<n::wire::Status>,
        budget: &CallBudget,
        callbacks: ChannelCallbacks<'_>,
    ) -> Result<super::service::VerifiedDeliveryEvidence> {
        budget.check()?;
        let lookup = n::wire::Request {
            version: 1,
            id: "00000000-0000-4000-8000-000000000001".into(),
            method: "handoff_lookup".into(),
            params: Parameters::Selector(selector.clone()),
        };
        self.authorize_with(&lookup, callbacks)?;
        budget.check()?;
        let source = callbacks.call(|| self.host.delivery_source(&self.selection, selector))?;
        budget.check()?;
        require(
            source.receipt == receipt
                && status
                    .as_ref()
                    .is_none_or(|status| source.status.as_ref() == Some(status))
                && source.event_range == receipt.event_range,
            "binding_mismatch",
        )?;
        n::check_receipt_inputs(&intent.receive, &receipt, &source.request_message)?;
        for (index, expected) in [
            serde_json::to_value(&source.request_message.info)?,
            serde_json::to_value(&source.request_message.parts[0])?,
        ]
        .into_iter()
        .enumerate()
        {
            let event = &source.events[index];
            require(
                event.aggregate_id == receipt.event_range.aggregate_id
                    && event.sequence == receipt.event_range.first_seq + index as u64
                    && event.payload == expected,
                "binding_mismatch",
            )?;
        }
        let info = &source.request_message.info;
        require(
            info.agent == self.selection.configuration.agent
                && info.model.model_id == self.selection.configuration.model_id
                && info.model.provider_id == self.selection.configuration.provider_id,
            "binding_mismatch",
        )?;
        if let Some(publication) = status.as_ref().and_then(|s| s.summary.publication.as_ref()) {
            let message = source
                .summary_message
                .as_ref()
                .ok_or(crate::Error("native_reporting_source_unqualified"))?;
            n::check_publication_inputs(
                publication,
                message,
                &intent.receive.destination,
                &self.selection.configuration,
                &receipt,
            )?;
        } else if status.is_some() {
            require(source.summary_message.is_none(), "binding_mismatch")?;
        }
        let evidence = Evidence {
            selector: selector.clone(),
            receipt,
            status,
            profile_ref: self.selection.profile_ref.clone(),
            verified_at_unix_ms: callbacks.clock(|| self.host.now_unix_ms())?,
        };
        schema::evidence(&evidence, &intent.receive)?;
        self.authorize_with(&lookup, callbacks)?;
        budget.check()?;
        Ok(super::service::VerifiedDeliveryEvidence::from_selected_source(evidence))
    }
}
fn check_consent(receive: &Receive, consent: &ConsentRecord, now: u64) -> Result<()> {
    consent.validate()?;
    let grant = &consent.grant;
    require(
        now <= SAFE
            && grant.not_before_unix_ms <= now
            && now < grant.expires_at_unix_ms
            && grant.receiver_id == receive.destination.receiver_id
            && grant.sender == receive.sender
            && grant.batch_ref == receive.batch_ref
            && grant.authorized_batch_vector_ref == receive.authorized_batch_vector_ref
            && grant.summary_policy == receive.summary_policy
            && grant.destination_ref == receive.destination_ref
            && grant.policy_sha256 == n_hash(n::DeliveryDomain::Policy, &receive.policy)?
            && grant.configuration_sha256 == receive.destination.configuration_sha256
            && grant.connection_sha256 == receive.destination.connection_sha256
            && receive.consent_ref
                == n::reference(
                    n::Domain::Delivery(n::DeliveryDomain::Consent),
                    &serde_json::to_value(consent)?,
                    &consent.consent_id,
                )?,
        "native_reporting_consent_unavailable",
    )
}
trait ParamsBinding {
    fn params_binding(&self, destination: &Destination) -> bool;
}
impl ParamsBinding for n::wire::Request {
    fn params_binding(&self, d: &Destination) -> bool {
        match &self.params {
            Parameters::Receive(r) => r.destination == *d,
            Parameters::Selector(s) => s.receiver_id == d.receiver_id,
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
