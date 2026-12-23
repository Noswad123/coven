use super::*;
use crate::handoff_reporting::native::tests::{fixture, prepared};
use std::{
    fs,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    sync::atomic::AtomicUsize,
    thread,
};
#[path = "../../../team_controller/tests/reporting_lane.rs"]
pub(in crate::handoff_reporting::native) mod normal_lane;

fn socket_fcntl(raw: std::os::fd::RawFd, command: libc::c_int, value: libc::c_int) -> libc::c_int {
    // SAFETY: callers retain ownership of raw; commands use integer arguments.
    unsafe { libc::fcntl(raw, command, value) }
}

fn assert_socket_flags(fd: &OwnedFd) {
    let descriptor_flags = socket_fcntl(fd.as_raw_fd(), libc::F_GETFD, 0);
    assert!(descriptor_flags >= 0);
    assert_ne!(descriptor_flags & libc::FD_CLOEXEC, 0);
    let status_flags = socket_fcntl(fd.as_raw_fd(), libc::F_GETFL, 0);
    assert!(status_flags >= 0);
    assert_ne!(status_flags & libc::O_NONBLOCK, 0);
}

#[test]
fn socket_setup_is_nonblocking_and_close_on_exec_before_connect() {
    let fd = nonblocking_socket().unwrap();
    assert_socket_flags(&fd);
}

#[test]
fn socket_setup_fcntl_fallback_sets_flags_and_keeps_io_nonblocking() {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let fd = OwnedFd::from(stream);
    // Rust creates close-on-exec streams; clear it to exercise the fallback.
    assert_eq!(socket_fcntl(fd.as_raw_fd(), libc::F_SETFD, 0), 0);
    let original = socket_fcntl(fd.as_raw_fd(), libc::F_GETFL, 0);
    assert!(original >= 0);
    let fd = configure_socket(fd, socket_fcntl).unwrap();
    assert_socket_flags(&fd);
    assert_eq!(
        socket_fcntl(fd.as_raw_fd(), libc::F_GETFL, 0),
        original | libc::O_NONBLOCK
    );
    let mut stream = UnixStream::from(fd);
    assert_eq!(
        stream.read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn socket_setup_each_fcntl_failure_closes_descriptor_without_later_calls() {
    for fail_at in 0..4 {
        let (stream, mut peer) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        let mut calls = 0;
        let result = configure_socket(OwnedFd::from(stream), |raw, command, value| {
            let current = calls;
            calls += 1;
            if current == fail_at {
                -1
            } else {
                socket_fcntl(raw, command, value)
            }
        });
        assert_eq!(result.unwrap_err().code(), "native_reporting_socket");
        assert_eq!(calls, fail_at + 1);
        // EOF proves the owned endpoint closed; unlike probing its raw number,
        // this assertion cannot race descriptor reuse in parallel tests.
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }
}

struct ControlledHost {
    source: bool,
    revoked: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
    revoke_at: usize,
    read: ReadAuthority,
}
impl ChannelHost for ControlledHost {
    fn now_unix_ms(&self) -> Result<u64> {
        Ok(1100)
    }
    fn read_authority(&self, _: &Selector) -> Result<&ReadAuthority> {
        Ok(&self.read)
    }
    fn approve_source(&self, s: &ChannelSelection) -> Result<()> {
        require(
            self.source && s.origin == Origin::Controlled,
            "controlled_source_absent",
        )
    }
    fn current(&self, _: &ChannelSelection, _: u64) -> Result<()> {
        let calls = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if calls >= self.revoke_at {
            self.revoked.store(true, Ordering::Release);
        }
        require(!self.revoked.load(Ordering::Acquire), "controlled_revoked")
    }
    fn authorize_receive(
        &self,
        _: &ChannelSelection,
        _: &Receive,
        _: &ConsentRecord,
        _: u64,
    ) -> Result<()> {
        Err(crate::Error("controlled_receive_not_enrolled"))
    }
    fn authorize_read(
        &self,
        _: &ChannelSelection,
        _: &Selector,
        _: &ReadAuthority,
        _: u64,
    ) -> Result<()> {
        Ok(())
    }
}
struct Peer {
    root: tempfile::TempDir,
    stop: Arc<AtomicBool>,
    connections: Arc<AtomicUsize>,
    requests: Arc<AtomicUsize>,
    bytes: Arc<AtomicUsize>,
    active: Arc<AtomicUsize>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let joined = thread.join();
            if !std::thread::panicking() {
                joined.unwrap();
            }
        }
    }
}
impl Peer {
    fn new(response: impl Fn(&n::wire::Request) -> Vec<u8> + Send + 'static) -> Self {
        Self::new_in(&std::env::temp_dir(), response)
    }
    fn new_in(
        parent: &Path,
        response: impl Fn(&n::wire::Request) -> Vec<u8> + Send + 'static,
    ) -> Self {
        let root = tempfile::Builder::new()
            .prefix("np")
            .tempdir_in(parent)
            .unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let path = root.path().join("s");
        assert!(path.as_os_str().as_encoded_bytes().len() <= 100);
        let listener = UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let connections = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let bytes = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let (byte_count, live) = (bytes.clone(), active.clone());
        let (done, accepts, reads) = (stop.clone(), connections.clone(), requests.clone());
        let thread = thread::spawn(move || {
            while !done.load(Ordering::Acquire) {
                let (mut stream, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(e) => panic!("controlled accept: {e}"),
                };
                accepts.fetch_add(1, Ordering::SeqCst);
                live.fetch_add(1, Ordering::SeqCst);
                stream.set_nonblocking(true).unwrap();
                let mut request = Vec::new();
                let mut block = [0u8; 8192];
                while !done.load(Ordering::Acquire) {
                    match stream.read(&mut block) {
                        Ok(0) => break,
                        Ok(count) => {
                            byte_count.fetch_add(count, Ordering::SeqCst);
                            request.extend_from_slice(&block[..count]);
                            assert!(request.len() <= MAX_WIRE);
                            if !request.contains(&b'\n') {
                                continue;
                            }
                            let request: n::wire::Request = n::decode_frame(&request).unwrap();
                            reads.fetch_add(1, Ordering::SeqCst);
                            let reply = response(&request);
                            let mut sent = 0;
                            while sent < reply.len() && !done.load(Ordering::Acquire) {
                                match stream.write(&reply[sent..]) {
                                    Ok(0) => break,
                                    Ok(count) => sent += count,
                                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                        thread::sleep(Duration::from_millis(1))
                                    }
                                    Err(_) => break,
                                }
                            }
                            // Empty response deliberately stalls until the client
                            // closes or teardown cancels this controlled peer.
                            if !reply.is_empty() {
                                break;
                            }
                            request_loop_wait(&mut stream, &done);
                            break;
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(1))
                        }
                        Err(_) => break,
                    }
                }
                live.fetch_sub(1, Ordering::SeqCst);
            }
        });
        Self {
            root,
            stop,
            connections,
            requests,
            bytes,
            active,
            thread: Some(thread),
        }
    }
    fn selection(&self) -> ChannelSelection {
        let mut destination = prepared().receive.destination;
        let d = fs::metadata(self.root.path()).unwrap();
        let p = fs::metadata(self.root.path().join("s")).unwrap();
        destination.directory = self.root.path().to_str().unwrap().into();
        destination.socket = self.root.path().join("s").to_str().unwrap().into();
        destination.directory_device = d.dev().to_string();
        destination.directory_inode = d.ino().to_string();
        destination.socket_device = p.dev().to_string();
        destination.socket_inode = p.ino().to_string();
        ChannelSelection {
            destination,
            configuration: fixture("configuration"),
            connection: fixture("connection"),
            profile_ref: ExactRef {
                id: "controlled".into(),
                sha256: "a".repeat(64),
            },
            directory_identity: identity(&d),
            socket_identity: identity(&p),
            peer_uid: p.uid(),
            peer_gid: p.gid(),
            origin: Origin::Controlled,
        }
    }
    fn channel(&self, source: bool, revoke_at: usize) -> Result<SelectedChannel> {
        SelectedChannel::provision(
            self.selection(),
            Box::new(ControlledHost {
                source,
                revoked: Arc::new(AtomicBool::new(false)),
                calls: Arc::new(AtomicUsize::new(0)),
                revoke_at,
                read: fixture("read_authority"),
            }),
        )
    }
}
fn request_loop_wait(stream: &mut UnixStream, done: &AtomicBool) {
    let mut byte = [0];
    while !done.load(Ordering::Acquire) {
        match stream.read(&mut byte) {
            Ok(0) => break,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(1))
            }
            _ => break,
        }
    }
}
fn lookup() -> n::wire::Request {
    let read: ReadAuthority = fixture("read_authority");
    n::wire::Request {
        version: 1,
        id: "00000000-0000-4000-8000-000000000011".into(),
        method: "handoff_lookup".into(),
        params: Parameters::Selector(Selector {
            contract: n::DELIVERY.into(),
            receiver_id: read.receiver_id.clone(),
            delivery_key: read.delivery_key.clone(),
            expected_binding_sha256: read.binding_sha256.clone(),
            read_authorization_ref: n::reference(
                n::Domain::Delivery(n::DeliveryDomain::ReadAuthority),
                &serde_json::to_value(&read).unwrap(),
                &read.read_id,
            )
            .unwrap(),
        }),
    }
}
fn not_found(request: &n::wire::Request) -> Vec<u8> {
    n::encode_frame(&n::wire::Reply {
        version: 1,
        id: Some(request.id.clone()),
        runtime_id: prepared().receive.destination.runtime_id,
        result: Some(Box::new(Success::Lookup {
            outcome: "not_found".into(),
            receipt_ref: None,
            receipt: None,
        })),
        error: None,
    })
    .unwrap()
}
fn budget(ms: u64, stopped: Arc<AtomicBool>) -> CallBudget {
    CallBudget::new(Instant::now() + Duration::from_millis(ms), stopped).unwrap()
}

#[test]
fn actual_controlled_unix_one_frame_one_connection_and_strict_correlation() {
    let peer = Peer::new(not_found);
    let channel = peer.channel(true, usize::MAX).unwrap();
    let result = channel
        .exchange(
            &lookup(),
            &budget(500, Arc::new(AtomicBool::new(false))),
            || Ok(()),
        )
        .unwrap();
    assert!(
        matches!(result.result.as_deref(), Some(Success::Lookup { outcome, .. }) if outcome == "not_found")
    );
    assert_eq!(peer.connections.load(Ordering::SeqCst), 1);
    assert_eq!(peer.requests.load(Ordering::SeqCst), 1);
    let peer = Peer::new(|r| {
        let mut raw = not_found(r);
        raw[20] ^= 1;
        raw
    });
    assert!(
        peer.channel(true, usize::MAX)
            .unwrap()
            .exchange(
                &lookup(),
                &budget(500, Arc::new(AtomicBool::new(false))),
                || Ok(())
            )
            .is_err()
    );
    assert_eq!(peer.requests.load(Ordering::SeqCst), 1);
}

#[test]
fn stalled_peer_is_deadline_and_stop_preemptible_without_worker_threads() {
    for cancel in [false, true] {
        let peer = Peer::new(|_| vec![]);
        let channel = peer.channel(true, usize::MAX).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (signal, requests) = (stop.clone(), peer.requests.clone());
        let canceller = thread::spawn(move || {
            if cancel {
                let until = Instant::now() + Duration::from_secs(1);
                while requests.load(Ordering::Acquire) == 0 && Instant::now() < until {
                    thread::sleep(Duration::from_millis(1));
                }
                signal.store(true, Ordering::Release);
            }
        });
        let started = Instant::now();
        let result = channel.exchange(
            &lookup(),
            &budget(if cancel { 1000 } else { 50 }, stop),
            || Ok(()),
        );
        canceller.join().unwrap();
        assert_eq!(
            result.unwrap_err().code(),
            if cancel {
                "native_reporting_cancelled"
            } else {
                "native_reporting_deadline"
            }
        );
        assert!(started.elapsed() < Duration::from_millis(500));
        assert_eq!(peer.connections.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn missing_source_operator_native_callback_drift_and_final_gate_send_zero_bytes() {
    let peer = Peer::new(not_found);
    assert!(peer.channel(false, usize::MAX).is_err());
    let mut selection = peer.selection();
    selection.origin = Origin::OperatorNative;
    assert!(
        SelectedChannel::provision(
            selection,
            Box::new(ControlledHost {
                source: true,
                revoked: Arc::new(AtomicBool::new(false)),
                calls: Arc::new(AtomicUsize::new(0)),
                revoke_at: usize::MAX,
                read: fixture("read_authority")
            })
        )
        .is_err()
    );
    assert!(
        peer.channel(true, 2)
            .unwrap()
            .exchange(
                &lookup(),
                &budget(500, Arc::new(AtomicBool::new(false))),
                || Ok(())
            )
            .is_err()
    );
    assert!(
        peer.channel(true, usize::MAX)
            .unwrap()
            .exchange(
                &lookup(),
                &budget(500, Arc::new(AtomicBool::new(false))),
                || Err(crate::Error("controlled_basis_drift"))
            )
            .is_err()
    );
    assert_eq!(peer.requests.load(Ordering::SeqCst), 0);
}

#[test]
fn changed_socket_identity_or_symlink_alias_never_connects() {
    let peer = Peer::new(not_found);
    let channel = peer.channel(true, usize::MAX).unwrap();
    let path = peer.root.path().join("s");
    fs::rename(&path, peer.root.path().join("old")).unwrap();
    let _replacement = UnixListener::bind(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        channel
            .exchange(
                &lookup(),
                &budget(500, Arc::new(AtomicBool::new(false))),
                || Ok(())
            )
            .is_err()
    );
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(peer.root.path().join("old"), &path).unwrap();
    assert!(
        channel
            .exchange(
                &lookup(),
                &budget(500, Arc::new(AtomicBool::new(false))),
                || Ok(())
            )
            .is_err()
    );
    assert_eq!(peer.connections.load(Ordering::SeqCst), 0);
}

#[test]
fn oversized_or_multiple_lf_reply_is_rejected_without_retry() {
    for multiple in [false, true] {
        let peer = Peer::new(move |r| {
            if multiple {
                let mut raw = not_found(r);
                raw.push(b'\n');
                raw
            } else {
                vec![b'x'; MAX_WIRE + 1]
            }
        });
        assert!(
            peer.channel(true, usize::MAX)
                .unwrap()
                .exchange(
                    &lookup(),
                    &budget(500, Arc::new(AtomicBool::new(false))),
                    || Ok(())
                )
                .is_err()
        );
        assert_eq!(peer.connections.load(Ordering::SeqCst), 1);
        assert_eq!(peer.requests.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn receive_stays_unavailable_without_a_durable_j_permit_service() {
    let peer = Peer::new(not_found);
    let channel = peer.channel(true, usize::MAX).unwrap();
    let mut request = lookup();
    request.method = "handoff_receive".into();
    request.params = Parameters::Receive(Box::new(prepared().receive));
    let error = channel
        .exchange(
            &request,
            &budget(500, Arc::new(AtomicBool::new(false))),
            || Ok(()),
        )
        .unwrap_err();
    assert_eq!(error.code(), "native_reporting_dispatch_unavailable");
    assert_eq!(peer.connections.load(Ordering::SeqCst), 0);
    assert_eq!(peer.requests.load(Ordering::SeqCst), 0);
}

struct LiveReportingHost {
    generation: std::rc::Rc<std::cell::RefCell<String>>,
    now: std::rc::Rc<std::cell::Cell<u64>>,
    release: std::rc::Rc<super::super::release::ReleaseAuthority>,
    clock_hook: SourceHook,
    authorizations: std::rc::Rc<std::cell::Cell<usize>>,
    eye: Option<crate::coordination::native::ReportingClock>,
}
impl super::super::service::ReportingHost for LiveReportingHost {
    fn release_snapshot(&self, generation: &str) -> Result<super::super::release::ReleaseSnapshot> {
        if let Some(eye) = &self.eye {
            eye.observe_callback();
        }
        self.current(generation)?;
        self.release.snapshot()
    }
    fn now_unix_ms(&self) -> Result<u64> {
        if let Some(eye) = &self.eye {
            eye.observe_callback();
        }
        if let Some(action) = self.clock_hook.borrow_mut().take() {
            action();
        }
        Ok(self.now.get())
    }
    fn authorize(&self, _: &types::Request, _: bool) -> Result<()> {
        if let Some(eye) = &self.eye {
            eye.observe_callback();
        }
        self.authorizations.set(self.authorizations.get() + 1);
        Ok(())
    }
    fn authorize_read(&self, _: Option<&ExactRef>) -> Result<()> {
        if let Some(eye) = &self.eye {
            eye.observe_callback();
        }
        Ok(())
    }
    fn owner_generation(&self) -> Result<String> {
        if let Some(eye) = &self.eye {
            eye.observe_callback();
        }
        Ok(self.generation.borrow().clone())
    }
    fn current(&self, generation: &str) -> Result<()> {
        if let Some(eye) = &self.eye {
            eye.observe_callback();
        }
        require(*self.generation.borrow() == generation, "owner_unavailable")
    }
}
struct LiveChannelHost {
    consent: ConsentRecord,
    read: ReadAuthority,
    source: PathBuf,
    now: std::rc::Rc<std::cell::Cell<u64>>,
    release: std::rc::Rc<super::super::release::ReleaseAuthority>,
    receive_hook: ReceiveHook,
    source_hook: SourceHook,
    after_source: SourceHook,
    source_reads: std::rc::Rc<std::cell::Cell<usize>>,
    eye: Option<crate::coordination::native::ReportingClock>,
    readiness: std::rc::Rc<std::cell::Cell<bool>>,
}
type ReceiveHook = std::rc::Rc<std::cell::RefCell<Option<(usize, Box<dyn FnMut()>)>>>;
type SourceHook = std::rc::Rc<std::cell::RefCell<Option<Box<dyn FnOnce()>>>>;
impl ChannelHost for LiveChannelHost {
    fn release_snapshot(&self) -> Result<super::super::release::ReleaseSnapshot> {
        if let Some(eye) = &self.eye {
            eye.observe_callback();
        }
        self.readiness.set(true);
        self.release.snapshot()
    }
    fn now_unix_ms(&self) -> Result<u64> {
        if let Some(eye) = &self.eye {
            eye.observe_callback();
        }
        Ok(self.now.get())
    }
    fn current(&self, _: &ChannelSelection, _: u64) -> Result<()> {
        if let Some(eye) = &self.eye {
            eye.observe_callback();
        }
        Ok(())
    }
    fn consent(&self, _: &Receive) -> Result<&ConsentRecord> {
        if let Some(eye) = &self.eye {
            eye.observe_callback();
        }
        Ok(&self.consent)
    }
    fn read_authority(&self, _: &Selector) -> Result<&ReadAuthority> {
        if let Some(eye) = &self.eye {
            eye.observe_callback();
        }
        Ok(&self.read)
    }
    fn authorize_receive(
        &self,
        _: &ChannelSelection,
        _: &Receive,
        _: &ConsentRecord,
        _: u64,
    ) -> Result<()> {
        if let Some(eye) = &self.eye {
            eye.observe_callback();
        }
        let action = {
            let mut hook = self.receive_hook.borrow_mut();
            if let Some((remaining, _)) = hook.as_mut() {
                *remaining -= 1;
            }
            if hook.as_ref().is_some_and(|(remaining, _)| *remaining == 0) {
                hook.take()
            } else {
                None
            }
        };
        if let Some((_, mut action)) = action {
            action();
        }
        Ok(())
    }
    fn authorize_read(
        &self,
        _: &ChannelSelection,
        _: &Selector,
        _: &ReadAuthority,
        _: u64,
    ) -> Result<()> {
        if let Some(eye) = &self.eye {
            eye.observe_callback();
        }
        Ok(())
    }
    fn approve_source(&self, selection: &ChannelSelection) -> Result<()> {
        if let Some(eye) = &self.eye {
            eye.observe_callback();
        }
        require(selection.origin == Origin::Controlled, "source_unqualified")
    }
    fn delivery_source(&self, _: &ChannelSelection, _: &Selector) -> Result<DeliverySource> {
        if let Some(eye) = &self.eye {
            eye.observe_callback();
        }
        self.source_reads.set(self.source_reads.get() + 1);
        if let Some(action) = self.source_hook.borrow_mut().take() {
            action();
        }
        let v = n::parse_json(&crate::read_fs::read_regular(&self.source, MIB)?)?;
        let source = DeliverySource {
            receipt: serde_json::from_value(v["receipt"].clone())?,
            status: serde_json::from_value(v["status"].clone())?,
            request_message: serde_json::from_value(v["message"].clone())?,
            summary_message: None,
            event_range: serde_json::from_value(v["receipt"]["event_range"].clone())?,
            events: std::array::from_fn(|index| DeliveryEvent {
                aggregate_id: v["events"][index]["aggregate_id"].as_str().unwrap().into(),
                sequence: v["events"][index]["sequence"].as_u64().unwrap(),
                payload: v["events"][index]["payload"].clone(),
            }),
        };
        if let Some(action) = self.after_source.borrow_mut().take() {
            action();
        }
        Ok(source)
    }
}

#[test]
fn actual_guarded_k_durable_j_one_live_permit_lost_ack_and_historical_read_recovery() {
    for mode in 0..4 {
        run_delivery(mode);
    }
}
#[derive(Default)]
struct ReconcileIo {
    frames: AtomicUsize,
    syncs: AtomicUsize,
    stop: Option<Arc<AtomicBool>>,
    stage_inventory: std::cell::Cell<bool>,
}
impl crate::storage::EvidenceIo for ReconcileIo {
    fn write(&self, file: &mut fs::File, bytes: &[u8]) -> std::io::Result<()> {
        let v: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        self.stage_inventory.set(
            v["leaves"]
                .as_array()
                .is_some_and(|leaves| leaves.len() % 2 == 1)
                && v["holds"] == serde_json::json!([])
                && v["temps"] == serde_json::json!([]),
        );
        file.write_all(bytes)
    }
    fn link(&self, source: &Path, target: &Path) -> std::io::Result<()> {
        fs::hard_link(source, target)?;
        self.frames.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
        crate::platform::sync_directory(path)?;
        if path.ends_with(DIRECTORY) {
            self.syncs.fetch_add(1, Ordering::SeqCst);
        } else if self.stage_inventory.get() {
            if let Some(stop) = &self.stop {
                stop.store(true, Ordering::Release);
            }
        }
        Ok(())
    }
}
/// Explicit test-only byte inspection, never an ownership/admission factory.
fn reporting_files(
    root: &Path,
    owner: &Path,
) -> std::collections::BTreeMap<(String, std::ffi::OsString), Vec<u8>> {
    let mut snapshot = std::collections::BTreeMap::new();
    let mut total = 0usize;
    for (label, directory) in [
        ("journal", root.join(DIRECTORY)),
        ("ownership", owner.to_owned()),
    ] {
        for entry in fs::read_dir(directory).unwrap().take(275) {
            let entry = entry.unwrap();
            let metadata = fs::symlink_metadata(entry.path()).unwrap();
            assert!(metadata.is_file() && !metadata.file_type().is_symlink());
            let data = crate::read_fs::read_regular(&entry.path(), 16 * MIB).unwrap();
            total += data.len();
            assert!(total <= 32 * MIB && snapshot.len() < 274);
            assert!(
                snapshot
                    .insert((label.into(), entry.file_name()), data)
                    .is_none()
            );
        }
    }
    snapshot
}
fn run_delivery(mode: u8) {
    if matches!(mode, 76..=79) {
        crate::coordination::native::ReportingClock::with_controlled_fixture(
            |root, caller, query, workspace, clock| {
                run_fixture_domain(mode, root, caller, query, workspace, None, Some(clock));
            },
        );
    } else if matches!(mode, 20..=22) {
        crate::coordination::native::with_reporting_temporal_fixture(
            |root, caller, query, workspace, clock| {
                run_temporal_fixture(mode, root, caller, query, workspace, clock)
            },
        );
    } else {
        crate::coordination::native::with_reporting_fixture(|root, caller, query, workspace| {
            run_fixture(mode, root, caller, query, workspace, None)
        });
    }
}
pub(crate) fn run_temporal_fixture(
    mode: u8,
    root: &Path,
    caller: &crate::coordination::native::TrustedCoordinationCaller,
    query: Vec<u8>,
    workspace: Workspace,
    clock: crate::coordination::native::ReportingClock,
) {
    run_fixture(mode, root, caller, query, workspace, Some(clock));
}
fn run_fixture(
    mode: u8,
    root: &Path,
    caller: &crate::coordination::native::TrustedCoordinationCaller,
    query: Vec<u8>,
    workspace: Workspace,
    temporal: Option<crate::coordination::native::ReportingClock>,
) {
    run_fixture_domain(mode, root, caller, query, workspace, temporal, None);
}
fn run_fixture_domain(
    mode: u8,
    root: &Path,
    caller: &crate::coordination::native::TrustedCoordinationCaller,
    query: Vec<u8>,
    workspace: Workspace,
    temporal: Option<crate::coordination::native::ReportingClock>,
    domain_clock: Option<crate::coordination::native::ReportingClock>,
) {
    use crate::handoff_reporting::native::{
        journal::KnownOwnership,
        service::{NativeReporting, ReportingCaller},
    };
    use crate::storage::WorkspaceGuard;
    use serde_json::json;
    let lost_ack = matches!(mode, 1 | 9 | 50..=56);
    let source_dir = tempfile::tempdir().unwrap();
    let source_path = source_dir.path().join("native-source");
    let writer_path = source_path.clone();
    let sends = Arc::new(AtomicUsize::new(0));
    let receiver_sends = sends.clone();
    let peer = Peer::new(move |request| {
        let mut reply = n::wire::Reply {
            version: 1,
            id: Some(request.id.clone()),
            runtime_id: prepared().receive.destination.runtime_id,
            result: None,
            error: None,
        };
        match &request.params {
            Parameters::Receive(receive) => {
                assert_eq!(receiver_sends.fetch_add(1, Ordering::SeqCst), 0);
                // Actual strict native DTO construction in the controlled
                // selected source, independent of the socket DTO parser.
                let mut message: NativeRequestMessage = fixture("request_message");
                message.parts[0].text = receive.report_utf8.clone();
                let mut receipt: n::wire::Receipt = fixture("receipt");
                receipt.delivery_key = receive.delivery_key.clone();
                receipt.binding_sha256 = n_hash(n::DeliveryDomain::Binding, receive).unwrap();
                receipt.report_ref = receive.report_ref.clone();
                receipt.report_bytes = receive.report_bytes;
                receipt.report_sha256 = receive.report_sha256.clone();
                receipt.batch_ref = receive.batch_ref.clone();
                receipt.authorized_batch_vector_ref = receive.authorized_batch_vector_ref.clone();
                receipt.destination_ref = receive.destination_ref.clone();
                receipt.consent_ref = receive.consent_ref.clone();
                receipt.message.message_sha256 =
                    n_hash(n::DeliveryDomain::Message, &message).unwrap();
                n::check_receipt_inputs(receive, &receipt, &message).unwrap();
                let receipt_ref = n::reference(
                    n::Domain::Delivery(n::DeliveryDomain::Receipt),
                    &serde_json::to_value(&receipt).unwrap(),
                    &receipt.receipt_id,
                )
                .unwrap();
                let mut status = n::wire::Status {
                    contract: n::DELIVERY.into(),
                    receiver_id: receipt.receiver_id.clone(),
                    delivery_key: receipt.delivery_key.clone(),
                    binding_sha256: receipt.binding_sha256.clone(),
                    revision: 1,
                    receipt_ref: receipt_ref.clone(),
                    message_presence: "complete".into(),
                    scheduling: Scheduling {
                        state: "waiting_idle".into(),
                        acceptance_owner_generation: receipt.acceptance_owner_generation.clone(),
                        claim_id: None,
                        runtime_id: None,
                        reason: None,
                    },
                    turn: Turn {
                        state: "not_observed".into(),
                        turn_id: None,
                        assistant_message_id: None,
                        reason: None,
                    },
                    summary: Summary {
                        state: "unestablished".into(),
                        publication_ref: None,
                        publication: None,
                    },
                };
                set_initial_status(&mut status, mode);
                status.validate().unwrap();
                let bytes =
                            encode(&json!({"receipt":receipt,"status":status,"message":message,
                            "events":[{"aggregate_id":receipt.event_range.aggregate_id,"sequence":receipt.event_range.first_seq,"payload":message.info},
                            {"aggregate_id":receipt.event_range.aggregate_id,"sequence":receipt.event_range.last_seq,"payload":message.parts[0]}]}))
                                .unwrap();
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&writer_path)
                    .unwrap();
                file.write_all(&bytes).unwrap();
                file.sync_all().unwrap();
                crate::platform::sync_directory(writer_path.parent().unwrap()).unwrap();
                reply.result = Some(Box::new(Success::Received {
                    receipt_ref,
                    receipt: Box::new(receipt),
                    status: Box::new(status),
                }));
                if lost_ack {
                    return vec![];
                }
            }
            Parameters::Selector(_) => {
                if !writer_path.exists() {
                    reply.result = Some(Box::new(Success::Lookup {
                        outcome: "not_found".into(),
                        receipt_ref: None,
                        receipt: None,
                    }));
                    return n::encode_frame(&reply).unwrap();
                }
                let v = n::parse_json(&fs::read(&writer_path).unwrap()).unwrap();
                if request.method == "handoff_lookup" {
                    if mode == 55 {
                        reply.result = Some(Box::new(Success::Lookup {
                            outcome: "not_found".into(),
                            receipt_ref: None,
                            receipt: None,
                        }));
                        return n::encode_frame(&reply).unwrap();
                    }
                    let mut receipt: n::wire::Receipt =
                        serde_json::from_value(v["receipt"].clone()).unwrap();
                    if mode == 53 {
                        receipt.accepted_at_unix_ms += 1;
                    }
                    let receipt_ref = n::reference(
                        n::Domain::Delivery(n::DeliveryDomain::Receipt),
                        &serde_json::to_value(&receipt).unwrap(),
                        &receipt.receipt_id,
                    )
                    .unwrap();
                    reply.result = Some(Box::new(Success::Lookup {
                        outcome: "found".into(),
                        receipt_ref: Some(receipt_ref),
                        receipt: Some(Box::new(receipt)),
                    }));
                } else {
                    if mode == 9 {
                        reply.error = Some(WireError {
                            code: "storage_unavailable".into(),
                            delivery: "rejected".into(),
                            receipt_ref: None,
                        });
                    } else {
                        reply.result = Some(Box::new(Success::Status {
                            outcome: "found".into(),
                            status: Some(Box::new(
                                serde_json::from_value(v["status"].clone()).unwrap(),
                            )),
                        }));
                    }
                }
            }
        }
        n::encode_frame(&reply).unwrap()
    });
    let selection = peer.selection();
    let guard = WorkspaceGuard::existing(root, Duration::ZERO).unwrap();
    let report = derive_report(root, &query, caller, &guard).unwrap();
    assert_eq!(report.basis.rows.len(), 4);
    let mut receive = prepared().receive;
    receive.destination = selection.destination.clone();
    let dh = n_hash(n::DeliveryDomain::Destination, &receive.destination).unwrap();
    receive.destination_ref = ExactRef {
        id: dh.clone(),
        sha256: dh,
    };
    receive.report_ref = n::reference(
        n::Domain::Reporting(n::ReportingDomain::Report),
        &serde_json::to_value(&report).unwrap(),
        &report.logical_summary_key,
    )
    .unwrap();
    receive.logical_summary_key = report.logical_summary_key.clone();
    receive.basis_sha256 = report.basis_sha256.clone();
    receive.report_utf8 = report.summary_utf8.clone();
    receive.report_bytes = receive.report_utf8.len() as u64;
    receive.report_sha256 = n::raw_sha256(receive.report_utf8.as_bytes());
    receive.batch_ref = report.batch_ref.clone();
    receive.authorized_batch_vector_ref = report.basis.authorized_batch_vector_ref.clone();
    receive.sender.controller_authority_id = report.basis.rows[0].caller.authority_id.clone();
    receive.sender.run_id = report.basis.rows[0].caller.run_id.clone();
    receive.delivery_key = n_hash(
        n::DeliveryDomain::DeliveryKey,
        &DeliveryKey {
            logical_summary_key: receive.logical_summary_key.clone(),
            destination_ref: receive.destination_ref.clone(),
        },
    )
    .unwrap();
    let mut consent: ConsentRecord = fixture("consent");
    consent.grant.sender = receive.sender.clone();
    consent.grant.batch_ref = receive.batch_ref.clone();
    consent.grant.authorized_batch_vector_ref = receive.authorized_batch_vector_ref.clone();
    consent.grant.destination_ref = receive.destination_ref.clone();
    if temporal.is_some() {
        consent.grant.not_before_unix_ms = 0;
    }
    if mode == 23 {
        consent.grant.expires_at_unix_ms = 500000;
    }
    receive.consent_ref = n::reference(
        n::Domain::Delivery(n::DeliveryDomain::Consent),
        &serde_json::to_value(&consent).unwrap(),
        &consent.consent_id,
    )
    .unwrap();
    let mut read: ReadAuthority = fixture("read_authority");
    read.sender = receive.sender.clone();
    read.delivery_key = receive.delivery_key.clone();
    read.binding_sha256 = n_hash(n::DeliveryDomain::Binding, &receive).unwrap();
    if temporal.is_some() {
        read.not_before_unix_ms = 0;
    }
    if mode == 23 {
        read.expires_at_unix_ms = 500001;
    }
    let selector = Selector {
        contract: n::DELIVERY.into(),
        receiver_id: read.receiver_id.clone(),
        delivery_key: read.delivery_key.clone(),
        expected_binding_sha256: read.binding_sha256.clone(),
        read_authorization_ref: n::reference(
            n::Domain::Delivery(n::DeliveryDomain::ReadAuthority),
            &serde_json::to_value(&read).unwrap(),
            &read.read_id,
        )
        .unwrap(),
    };
    let now = temporal
        .as_ref()
        .map(|c| c.now.clone())
        .unwrap_or_else(|| std::rc::Rc::new(std::cell::Cell::new(1100)));
    let owner_release = super::super::release::ReleaseAuthority::controlled(now.clone());
    let readiness = std::rc::Rc::new(std::cell::Cell::new(false));
    let final_clocks = std::rc::Rc::new(std::cell::Cell::new(0));
    let final_samples = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let channel_release = if mode == 76 {
        let control = domain_clock.as_ref().unwrap();
        let (control, ready, calls) = (control.clone(), readiness.clone(), final_clocks.clone());
        super::super::release::ReleaseAuthority::controlled_with_sample_hook(
            now.clone(),
            Box::new(move || {
                calls.set(calls.get() + 1);
                if calls.get() == 2 {
                    assert!(
                        ready.get(),
                        "actual receive readiness must precede the final clock"
                    );
                    control.retire_selected_domain().unwrap();
                    control.final_sampled.set(true);
                }
            }),
            final_samples.clone(),
        )
    } else {
        super::super::release::ReleaseAuthority::controlled(now.clone())
    };
    let receive_hook: ReceiveHook = Default::default();
    let source_hook: SourceHook = Default::default();
    let after_source: SourceHook = Default::default();
    let source_reads = std::rc::Rc::new(std::cell::Cell::new(0));
    let clock_hook: SourceHook = Default::default();
    let channel = SelectedChannel::provision(
        selection,
        Box::new(LiveChannelHost {
            consent,
            read,
            source: source_path.clone(),
            now: now.clone(),
            release: channel_release,
            receive_hook: receive_hook.clone(),
            source_hook: source_hook.clone(),
            after_source: after_source.clone(),
            source_reads: source_reads.clone(),
            eye: domain_clock.clone(),
            readiness: readiness.clone(),
        }),
    )
    .unwrap();
    let owner = tempfile::tempdir().unwrap();
    let ownership =
        KnownOwnership::controlled(&guard, owner.path().into(), "authority", workspace).unwrap();
    drop(guard);
    let generation = std::rc::Rc::new(std::cell::RefCell::new("original-owner".into()));
    let authorizations = std::rc::Rc::new(std::cell::Cell::new(0));
    let reporting_caller = ReportingCaller::provision(
        root,
        caller,
        query.clone(),
        Box::new(LiveReportingHost {
            generation: generation.clone(),
            now: now.clone(),
            release: owner_release.clone(),
            clock_hook: clock_hook.clone(),
            authorizations: authorizations.clone(),
            eye: domain_clock.clone(),
        }),
    )
    .unwrap();
    let mut reporting = NativeReporting::provision(ownership, reporting_caller, channel);
    let mut request = types::Request {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        request_id: "prepare".into(),
        expected_revision: 0,
        at_unix_ms: now.get(),
        operation: Operation::Prepare(Box::new(Prepare { report, receive })),
    };
    if matches!(mode, 40..=48) {
        check_controller_budget(mode, root, reporting, request);
        assert_eq!(sends.load(Ordering::SeqCst), 0);
        return;
    }
    if matches!(mode, 60..=74) {
        check_publication_budget(mode, root, owner.path(), reporting, request);
        assert_eq!(sends.load(Ordering::SeqCst), 0);
        assert_eq!(peer.bytes.load(Ordering::SeqCst), 0);
        return;
    }
    reporting.prepare(&request).unwrap();
    let intent = reporting
        .lookup("prepare")
        .unwrap()
        .intent
        .unwrap()
        .reference()
        .unwrap();
    request.request_id = "claim".into();
    request.expected_revision = 2;
    request.operation = Operation::Claim(IntentSelector {
        intent_ref: intent.clone(),
    });
    let (_, permit) = reporting.claim(&request).unwrap();
    let permit = permit.unwrap();
    assert!(reporting.claim(&request).unwrap().1.is_none());
    if let Some(clock) = &temporal {
        clock.calls.set(0);
        clock.advance_to.set(Some(match mode {
            20 => 1000,
            21 => 1001,
            22 => 901,
            23 => 240001,
            _ => unreachable!(),
        }));
    }
    if mode == 2 {
        drop(permit);
        assert!(reporting.claim(&request).unwrap().1.is_none());
        assert_eq!(sends.load(Ordering::SeqCst), 0);
        return;
    }
    if mode == 3 {
        *generation.borrow_mut() = "replacement-owner".into();
    }
    if mode == 4 {
        let path = root.join("a/a");
        let release = owner_release.clone();
        *receive_hook.borrow_mut() = Some((
            3,
            Box::new(move || {
                fs::write(&path, b"changed selected source").unwrap();
                release.invalidate();
            }),
        ));
    }
    if mode == 5 {
        let clock = now.clone();
        *receive_hook.borrow_mut() = Some((3, Box::new(move || clock.set(10001))));
    }
    let writer = std::rc::Rc::new(std::cell::RefCell::new(None::<LockHolder>));
    let stopped = Arc::new(AtomicBool::new(false));
    if matches!(mode, 30..=35) {
        drop(permit);
        check_reconcile_preemption(
            mode,
            &reporting,
            request,
            &selector,
            &intent,
            ReconcileTest {
                root,
                peer: &peer,
                authorizations,
                stopped,
            },
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0);
        return;
    }
    if matches!(mode, 6..=8) {
        let root = root.to_owned();
        let writer = writer.clone();
        let stopped = stopped.clone();
        let action = move || {
            *writer.borrow_mut() =
                Some(LockHolder::start(root.clone(), stopped.clone(), mode != 7));
        };
        if mode == 8 {
            *source_hook.borrow_mut() = Some(Box::new(action));
        } else {
            *receive_hook.borrow_mut() = Some((2, Box::new(action)));
        }
    }
    if mode == 16 {
        let directory = root.join("owned-inventory-evidence");
        let catalog = n::parse_json(&fs::read(directory.join("catalog.json")).unwrap()).unwrap();
        let evidence = directory.join(match catalog["witness_backend"]["mode"].as_str() {
            Some("replace") => "evidence.json",
            Some("append") => "evidence.log",
            _ => panic!("unselected controlled witness backend"),
        });
        *receive_hook.borrow_mut() = Some((
            3,
            Box::new(move || {
                // Losing actual independently selected K ownership changes
                // its diagnostic Basis, without a fake progress/fact setter.
                fs::remove_file(&evidence).unwrap();
            }),
        ));
    }
    if mode == 17 {
        let clock = now.clone();
        *clock_hook.borrow_mut() = Some(Box::new(move || clock.set(10001)));
    }
    if mode == 18 {
        let release = owner_release.clone();
        *clock_hook.borrow_mut() = Some(Box::new(move || release.invalidate()));
    }
    let domain_loss = std::rc::Rc::new(std::cell::Cell::new(0));
    let selected_path = caller.domain.selected_path().to_owned();
    let saved_selector = selected_path.with_extension("saved");
    if mode == 75 {
        let reached = domain_loss.clone();
        let (path, saved) = (selected_path.clone(), saved_selector.clone());
        *receive_hook.borrow_mut() = Some((
            3,
            Box::new(move || {
                reached.set(reached.get() + 1);
                fs::rename(&path, &saved).unwrap();
            }),
        ));
    }
    let tail_guard = std::rc::Rc::new(std::cell::RefCell::new(None::<WorkspaceGuard>));
    let after_receive = std::rc::Rc::new(std::cell::Cell::new(0));
    let retired_at_source = std::rc::Rc::new(std::cell::Cell::new(0));
    let retired_at_tail_clock = std::rc::Rc::new(std::cell::Cell::new(0));
    let journal_before = matches!(mode, 77..=79).then(|| reporting_files(root, owner.path()));
    let claimed_before = matches!(mode, 77..=79).then(|| reporting.status(&intent).unwrap().intent);
    if matches!(mode, 77..=79) {
        let control = domain_clock.as_ref().unwrap().clone();
        let (reached, guard, receive_root) =
            (after_receive.clone(), tail_guard.clone(), root.to_owned());
        reporting.after_receive_for_test(move |reply| {
            assert!(
                matches!(reply.result.as_deref(), Some(Success::Received { .. })),
                "the physical receive must succeed first"
            );
            reached.set(reached.get() + 1);
            if mode == 78 {
                *guard.borrow_mut() =
                    Some(WorkspaceGuard::existing(&receive_root, Duration::ZERO).unwrap());
                control.retire_selected_domain().unwrap();
                control.final_sampled.set(true);
            }
        });
        if mode == 77 {
            let control = domain_clock.as_ref().unwrap().clone();
            let (reached, guard, root) = (
                retired_at_source.clone(),
                tail_guard.clone(),
                root.to_owned(),
            );
            *after_source.borrow_mut() = Some(Box::new(move || {
                *guard.borrow_mut() =
                    Some(WorkspaceGuard::existing(&root, Duration::ZERO).unwrap());
                control.retire_selected_domain().unwrap();
                control.final_sampled.set(true);
                reached.set(reached.get() + 1);
            }));
        } else if mode == 79 {
            let control = domain_clock.as_ref().unwrap().clone();
            let (hook, reached) = (clock_hook.clone(), retired_at_tail_clock.clone());
            *after_source.borrow_mut() = Some(Box::new(move || {
                *hook.borrow_mut() = Some(Box::new(move || {
                    control.retire_selected_domain().unwrap();
                    control.final_sampled.set(true);
                    reached.set(reached.get() + 1);
                }));
            }));
        }
    }
    let started = Instant::now();
    let retained_domain = domain_clock.as_ref().map(|control| {
        control.check_selected_member().unwrap();
        caller.domain.admit().unwrap()
    });
    let dispatch_budget = budget(
        if mode == 7 {
            350
        } else if lost_ack {
            250
        } else {
            5000
        },
        stopped,
    );
    dispatch_budget.check().unwrap();
    let result = reporting.dispatch(
        permit,
        "00000000-0000-4000-8000-000000000011".into(),
        &selector,
        &dispatch_budget,
    );
    if matches!(mode, 77..=79) {
        let control = domain_clock.as_ref().unwrap();
        dispatch_budget.check().unwrap(); // No deadline/quota false pass.
        assert_eq!(after_receive.get(), 1);
        assert_eq!(result.unwrap_err().code(), "scope_guard_retired");
        assert!(
            peer.bytes.load(Ordering::SeqCst) > 0,
            "these are post-send retirements, not zero-send proofs"
        );
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        assert_eq!(source_reads.get(), usize::from(mode != 78));
        assert_eq!(retired_at_source.get(), usize::from(mode == 77));
        assert_eq!(retired_at_tail_clock.get(), usize::from(mode == 79));
        assert!(control.final_sampled.get());
        assert_eq!(
            control.callbacks_after_final.get(),
            0,
            "no host callback may follow retirement"
        );
        assert_eq!(
            retained_domain.unwrap().check().unwrap_err().code(),
            "scope_guard_retired"
        );
        assert_eq!(
            reporting_files(root, owner.path()),
            journal_before.unwrap(),
            "claim frames and ownership/holds must remain byte-identical"
        );
        // The held guard makes an erroneous automatic tail acquisition exhaust
        // the original budget. Explicit test-only inspection happens afterwards.
        drop(tail_guard.borrow_mut().take());
        let (journal, _) = reporting.into_controlled_store();
        let guard = WorkspaceGuard::existing(root, Duration::ZERO).unwrap();
        assert_eq!(journal.head(&guard).unwrap().0, 4);
        let retained = journal.status(&intent, &guard).unwrap().intent;
        assert_eq!(retained, claimed_before.unwrap());
        assert_eq!(retained.state, State::Claimed);
        assert!(retained.evidence_refs.is_empty());
        return;
    }
    if mode == 76 {
        let control = domain_clock.as_ref().unwrap();
        dispatch_budget.check().unwrap();
        assert!(readiness.get());
        assert!(control.final_sampled.get());
        assert_eq!(final_clocks.get(), 2);
        assert_eq!(
            &*final_samples.borrow(),
            &[1100, 1100],
            "sampled values are captured after the retirement hook returns"
        );
        assert_eq!(result.unwrap_err().code(), "scope_guard_retired");
        assert_eq!(peer.bytes.load(Ordering::SeqCst), 0);
        assert_eq!(sends.load(Ordering::SeqCst), 0);
        assert_eq!(
            retained_domain.unwrap().check().unwrap_err().code(),
            "scope_guard_retired"
        );
        assert_eq!(
            control.check_selected_member().unwrap_err().code(),
            "selected_domain_retired"
        );
        assert_eq!(
            control.callbacks_after_final.get(),
            0,
            "no source/host callback may follow the final release sample"
        );
        return;
    }
    if mode == 75 {
        assert_eq!(domain_loss.get(), 1);
        assert_eq!(result.unwrap_err().code(), "scope_guard_retired");
        assert_eq!(peer.bytes.load(Ordering::SeqCst), 0);
        assert_eq!(sends.load(Ordering::SeqCst), 0);
        fs::rename(saved_selector, selected_path).unwrap();
        assert_eq!(
            caller.domain.admit().err().unwrap().code(),
            "scope_guard_retired"
        );
        assert_eq!(
            reporting.claim(&request).err().unwrap().code(),
            "scope_guard_retired"
        );
        return;
    }
    if let Some(clock) = temporal {
        assert!(
            clock.calls.get() > 0,
            "clock must advance INSIDE an actual K source callback"
        );
        if matches!(mode, 21 | 23) {
            assert_eq!(result.unwrap_err().code(), "source_blocked");
            assert_eq!(peer.bytes.load(Ordering::SeqCst), 0);
            assert_eq!(sends.load(Ordering::SeqCst), 0);
            assert_eq!(
                reporting.status(&intent).unwrap().intent.state,
                State::Withheld
            );
            assert!(reporting.claim(&request).unwrap().1.is_none());
        } else {
            result.unwrap();
            assert_eq!(sends.load(Ordering::SeqCst), 1);
            assert_eq!(
                reporting.status(&intent).unwrap().intent.state,
                State::Received
            );
        }
        if matches!(mode, 20..=22) {
            assert_eq!(clock.calls.get(), 1);
        }
        return;
    }
    if matches!(mode, 6..=8) {
        assert!(
            writer.borrow().is_some(),
            "contention must reach the actual dispatch gate"
        );
        assert!(
            started.elapsed() < Duration::from_millis(750),
            "dispatch waited after preemption: {:?}",
            started.elapsed()
        );
        assert_eq!(
            result.unwrap_err().code(),
            if mode == 7 {
                "native_reporting_deadline"
            } else {
                "native_reporting_cancelled"
            }
        );
        drop(writer.borrow_mut().take());
        let until = Instant::now() + Duration::from_secs(1);
        while peer.active.load(Ordering::SeqCst) != 0 && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(peer.active.load(Ordering::SeqCst), 0);
        if mode != 8 {
            assert_eq!(peer.bytes.load(Ordering::SeqCst), 0);
        }
        assert_eq!(sends.load(Ordering::SeqCst), usize::from(mode == 8));
        assert_eq!(
            reporting.status(&intent).unwrap().intent.state,
            State::Claimed
        );
        assert!(reporting.claim(&request).unwrap().1.is_none());
        return;
    }
    if matches!(mode, 4 | 5 | 17 | 18) {
        assert_eq!(
            result.unwrap_err().code(),
            if matches!(mode, 4 | 18) {
                "owner_unavailable"
            } else {
                "native_reporting_consent_unavailable"
            }
        );
        assert_eq!(peer.bytes.load(Ordering::SeqCst), 0);
        assert_eq!(sends.load(Ordering::SeqCst), 0);
        assert!(reporting.claim(&request).unwrap().1.is_none());
        return;
    }
    if mode == 16 {
        assert_eq!(result.unwrap_err().code(), "source_blocked");
        assert_eq!(peer.bytes.load(Ordering::SeqCst), 0);
        let guard = WorkspaceGuard::existing(root, Duration::ZERO).unwrap();
        let changed = derive_report(root, &query, caller, &guard).unwrap();
        drop(guard);
        let original = reporting.status(&intent).unwrap().intent;
        assert_ne!(changed.basis, original.report.basis);
        assert_ne!(
            changed.logical_summary_key,
            original.report.logical_summary_key
        );
        assert_eq!(original.state, State::Withheld);
        assert!(reporting.claim(&request).unwrap().1.is_none());
        return;
    }
    if mode == 3 {
        assert!(result.is_err());
        assert_eq!(sends.load(Ordering::SeqCst), 0);
        assert_eq!(
            reporting.status(&intent).unwrap().intent.state,
            State::Withheld
        );
        return;
    }
    assert_eq!(result.is_err(), lost_ack, "{result:?}");
    assert_eq!(sends.load(Ordering::SeqCst), 1);
    if matches!(mode, 50..=56) {
        let root = root.to_path_buf();
        let path = source_path.clone();
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        if matches!(mode, 50 | 51 | 54) {
            *source_hook.borrow_mut() = Some(Box::new(move || {
                // Actual source/runtime callbacks must not run under J's guard.
                drop(WorkspaceGuard::existing(&root, Duration::ZERO).unwrap());
                match mode {
                    50 => stop.store(true, Ordering::Release),
                    51 => thread::sleep(Duration::from_millis(5100)),
                    54 => {
                        let mut v = n::parse_json(&fs::read(&path).unwrap()).unwrap();
                        v["message"]["info"]["forged"] = serde_json::json!(true);
                        fs::write(&path, encode(&v).unwrap()).unwrap();
                    }
                    _ => unreachable!(),
                }
            }));
        }
        request.request_id = "failed-read".into();
        request.expected_revision = 4;
        request.operation = Operation::Reconcile(IntentSelector {
            intent_ref: intent.clone(),
        });
        let mut selected = selector.clone();
        if mode == 52 {
            selected.expected_binding_sha256 = "a".repeat(64);
        }
        let connections = peer.connections.load(Ordering::SeqCst);
        let io = ReconcileIo {
            stop: (mode == 56).then(|| stopped.clone()),
            ..Default::default()
        };
        let result = reporting.reconcile_with_io(
            &request,
            &selected,
            "00000000-0000-4000-8000-000000000012".into(),
            "00000000-0000-4000-8000-000000000013".into(),
            &budget(5000, stopped),
            &io,
        );
        if mode == 56 {
            assert_eq!(result.err().unwrap().code(), "native_reporting_cancelled");
            assert_eq!(
                reporting.lookup(&request.request_id).unwrap().publication,
                types::Publication::Pending
            );
            assert_eq!(
                reporting.pending_request(&intent).unwrap(),
                Some(request.clone())
            );
            let connections = peer.connections.load(Ordering::SeqCst);
            let fresh = || budget(5000, Arc::new(AtomicBool::new(false)));
            let mut other = request.clone();
            other.request_id = "not-original".into();
            assert!(matches!(reporting.reconcile(&other, &selector,
                "00000000-0000-4000-8000-000000000012".into(),
                "00000000-0000-4000-8000-000000000013".into(), &fresh()), Err(e) if e.code() == "storage_uncertain"));
            now.set(10001);
            assert!(
                reporting
                    .reconcile(
                        &request,
                        &selector,
                        "00000000-0000-4000-8000-000000000012".into(),
                        "00000000-0000-4000-8000-000000000013".into(),
                        &fresh()
                    )
                    .unwrap()
                    .is_none()
            );
            assert_eq!(peer.connections.load(Ordering::SeqCst), connections);
            assert_eq!(
                reporting.status(&intent).unwrap().intent.state,
                State::Received
            );
            let mut claim = request.clone();
            claim.request_id = "claim".into();
            claim.expected_revision = 2;
            claim.operation = Operation::Claim(IntentSelector { intent_ref: intent });
            assert!(reporting.claim(&claim).unwrap().1.is_none());
            return;
        } else if mode == 55 {
            assert!(result.unwrap().is_none());
        } else {
            assert_eq!(io.frames.load(Ordering::SeqCst), 0);
            assert_eq!(io.syncs.load(Ordering::SeqCst), 0);
            let error = result.err().expect("untrusted/preempted read succeeded");
            if mode == 50 {
                assert_eq!(error.code(), "native_reporting_cancelled");
            }
            if mode == 51 {
                assert_eq!(error.code(), "native_reporting_deadline");
            }
            assert_eq!(
                reporting.lookup(&request.request_id).unwrap().outcome,
                "not_found"
            );
        }
        assert_eq!(
            reporting.status(&intent).unwrap().intent.state,
            State::Claimed
        );
        assert!(
            reporting
                .status(&intent)
                .unwrap()
                .intent
                .evidence_refs
                .is_empty()
        );
        if mode == 52 {
            assert_eq!(peer.connections.load(Ordering::SeqCst), connections);
        }
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        return;
    }
    if mode >= 10 {
        check_status_transition(&reporting, request, &selector, &intent, &source_path, mode);
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        return;
    }
    // Original execution consent has expired. Independent historical
    // read authority remains live and cannot create another permit.
    now.set(10001);
    request.at_unix_ms = 10001;
    request.request_id = "read-reconcile".into();
    request.expected_revision = if lost_ack { 4 } else { 6 };
    request.operation = Operation::Reconcile(IntentSelector {
        intent_ref: intent.clone(),
    });
    let read_started = Instant::now();
    let read_budget = budget(5000, Arc::new(AtomicBool::new(false)));
    let source_root = root.to_path_buf();
    *source_hook.borrow_mut() = Some(Box::new(move || {
        drop(WorkspaceGuard::existing(&source_root, Duration::ZERO).unwrap());
    }));
    let frames = ReconcileIo::default();
    let verified = reporting
        .reconcile_with_io(
            &request,
            &selector,
            "00000000-0000-4000-8000-000000000012".into(),
            "00000000-0000-4000-8000-000000000013".into(),
            &read_budget,
            &frames,
        )
        .unwrap_or_else(|error| {
            panic!(
                "recovery mode {mode}, reconcile after {:?}: {error}",
                read_started.elapsed()
            )
        })
        .unwrap();
    let reconciled_at = read_started.elapsed();
    assert_eq!(frames.frames.load(Ordering::SeqCst), 2);
    assert_eq!(frames.syncs.load(Ordering::SeqCst), 3); // Stage, exact-stage sync, Confirm.
    let committed = reporting.lookup(&request.request_id).unwrap();
    assert_eq!(
        committed.receipt.as_ref().unwrap().revision,
        request.expected_revision + 1
    );
    assert_eq!(committed.intent.as_ref().unwrap().state, State::Received);
    let replay_request = request.clone();
    let connections = peer.connections.load(Ordering::SeqCst);
    assert!(
        reporting
            .reconcile(
                &replay_request,
                &selector,
                "00000000-0000-4000-8000-000000000012".into(),
                "00000000-0000-4000-8000-000000000013".into(),
                &read_budget
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(peer.connections.load(Ordering::SeqCst), connections);
    assert_eq!(
        reporting.lookup(&replay_request.request_id).unwrap(),
        committed
    );
    if mode == 9 {
        assert!(verified.data().status.is_none());
        assert!(n::parse_json(&fs::read(&source_path).unwrap()).unwrap()["status"].is_object());
    }
    request.request_id = "record-received".into();
    request.expected_revision += 2;
    request.operation = Operation::Record(RecordOutcome {
        intent_ref: intent.clone(),
        evidence_ref: Some(reference(Domain::Evidence, verified.data()).unwrap()),
        state: RecordState::Received,
    });
    reporting
        .record(&request, Some(&verified), &read_budget)
        .unwrap_or_else(|error| panic!("recovery mode {mode}, reconcile took {reconciled_at:?}, record took {:?}, total {:?}: {error}",
            read_started.elapsed().saturating_sub(reconciled_at),read_started.elapsed()));
    assert_eq!(
        reporting.lookup(&request.request_id).unwrap().outcome,
        "not_found"
    );
    eprintln!(
        "J recovery mode {mode}: one decision/two frames {reconciled_at:?}, continuation {:?}, total {:?}",
        read_started.elapsed().saturating_sub(reconciled_at),
        read_started.elapsed()
    );
    assert_eq!(
        reporting.status(&intent).unwrap().intent.state,
        State::Received
    );
    assert_eq!(sends.load(Ordering::SeqCst), 1);
}

struct LockHolder {
    release: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

#[test]
fn controller_prepare_claim_reads_and_replay_share_stop_deadline_under_actual_contention() {
    for mode in 40..=45 {
        run_delivery(mode);
    }
}

#[test]
fn controller_confirmed_and_pending_claim_preemption_never_recovers_permit() {
    for mode in 46..=48 {
        run_delivery(mode);
    }
}

fn check_controller_budget(
    mode: u8,
    root: &Path,
    reporting: super::super::service::NativeReporting<'_>,
    mut request: types::Request,
) {
    use crate::handoff_reporting::native::ControllerReporting;
    let stopped = Arc::new(AtomicBool::new(false));
    if mode <= 41 {
        let holder = LockHolder::start(root.into(), stopped.clone(), mode == 40);
        let port = ControllerReporting::provision(reporting);
        let started = Instant::now();
        let result = port.prepare(&request, started + Duration::from_millis(350), stopped);
        assert_eq!(
            result.unwrap_err().code(),
            if mode == 40 {
                "native_reporting_cancelled"
            } else {
                "native_reporting_deadline"
            }
        );
        assert!(started.elapsed() < Duration::from_millis(750));
        drop(holder);
        return;
    }
    let call = budget(5000, stopped.clone());
    reporting
        .prepare_with_budget(&request, Some(&call))
        .unwrap();
    let intent = reporting
        .lookup_with_budget("prepare", Some(&call))
        .unwrap()
        .intent
        .unwrap()
        .reference()
        .unwrap();
    if mode == 44 {
        let holder = LockHolder::start(root.into(), stopped.clone(), true);
        let port = ControllerReporting::provision(reporting);
        let deadline = Instant::now() + Duration::from_secs(1);
        assert_eq!(
            port.lookup("prepare", deadline, stopped.clone())
                .unwrap_err()
                .code(),
            "native_reporting_cancelled"
        );
        let started = Instant::now();
        assert_eq!(
            port.status(&intent, deadline, stopped.clone())
                .unwrap_err()
                .code(),
            "native_reporting_cancelled"
        );
        assert_eq!(
            port.pending_request(&intent, deadline, stopped)
                .unwrap_err()
                .code(),
            "native_reporting_cancelled"
        );
        assert!(started.elapsed() < Duration::from_millis(250));
        drop(holder);
        return;
    }
    if mode == 45 {
        // Even an already-confirmed exact replay cannot renew a lock wait.
        let holder = LockHolder::start(root.into(), stopped.clone(), true);
        let started = Instant::now();
        assert_eq!(
            reporting
                .prepare_with_budget(&request, Some(&budget(1000, stopped)))
                .unwrap_err()
                .code(),
            "native_reporting_cancelled"
        );
        assert!(started.elapsed() < Duration::from_millis(750));
        drop(holder);
        return;
    }
    request.request_id = "claim".into();
    request.expected_revision = 2;
    request.operation = Operation::Claim(IntentSelector {
        intent_ref: intent.clone(),
    });
    if mode <= 43 {
        let holder = LockHolder::start(root.into(), stopped.clone(), mode == 42);
        let started = Instant::now();
        let result = reporting.claim_with_budget(&request, Some(&budget(350, stopped)));
        assert!(
            matches!(result, Err(error) if error.code() == if mode == 42 {
            "native_reporting_cancelled"
        } else { "native_reporting_deadline" })
        );
        assert!(started.elapsed() < Duration::from_millis(750));
        drop(holder);
        assert!(reporting.lookup("claim").unwrap().receipt.is_none());
        return;
    }
    let io = ClaimBoundaryIo {
        confirm: std::cell::Cell::new(false),
        stopped: stopped.clone(),
        pending: mode == 46,
        deadline: (mode == 48).then(|| Instant::now() + Duration::from_millis(1000)),
    };
    let call = CallBudget::new(
        io.deadline
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(5)),
        stopped,
    )
    .unwrap();
    assert!(
        reporting
            .claim_with_budget_io(&request, Some(&call), &io)
            .is_err()
    );
    let found = reporting.lookup("claim").unwrap();
    assert_eq!(
        found.publication,
        if mode == 46 {
            types::Publication::Pending
        } else {
            types::Publication::Confirmed
        }
    );
    // Explicit pending confirmation and historical replay are data-only too.
    let recovered = reporting
        .claim_with_budget(
            &request,
            Some(&budget(5000, Arc::new(AtomicBool::new(false)))),
        )
        .unwrap();
    assert!(recovered.1.is_none());
    assert_eq!(
        reporting.status(&intent).unwrap().intent.state,
        State::Claimed
    );
    assert!(reporting.claim(&request).unwrap().1.is_none());
}

struct ClaimBoundaryIo {
    confirm: std::cell::Cell<bool>,
    stopped: Arc<AtomicBool>,
    pending: bool,
    deadline: Option<Instant>,
}

struct PublicationCutIo {
    root: PathBuf,
    cut: &'static str,
    fail: bool,
    stopped: Arc<AtomicBool>,
    kind: std::cell::Cell<&'static str>,
    events: std::cell::RefCell<Vec<&'static str>>,
    temps: std::cell::RefCell<Vec<PathBuf>>,
}
impl PublicationCutIo {
    fn step(&self, event: &'static str) -> std::io::Result<()> {
        assert!(!self.stopped.load(Ordering::Acquire), "late phase {event}");
        self.events.borrow_mut().push(event);
        if event == self.cut {
            self.stopped.store(true, Ordering::Release);
            if self.fail {
                return Err(std::io::Error::other("controlled partial publication"));
            }
        }
        Ok(())
    }
}
impl crate::storage::EvidenceIo for PublicationCutIo {
    fn temporary(&self, parent: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        let temp = tempfile::NamedTempFile::new_in(parent)?;
        self.temps.borrow_mut().push(temp.path().into());
        self.step(if parent.ends_with(DIRECTORY) {
            "frame-temp"
        } else {
            "inventory-temp"
        })?;
        Ok(temp)
    }
    fn write(&self, file: &mut fs::File, bytes: &[u8]) -> std::io::Result<()> {
        let v: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        self.kind.set(if v["phase"].is_string() {
            "frame"
        } else if v["holds"] == serde_json::json!([]) && v["temps"] == serde_json::json!([]) {
            match v["leaves"].as_array().unwrap().len() {
                3 => "stage",
                4 => "confirm",
                _ => "inventory",
            }
        } else {
            "inventory"
        });
        file.write_all(bytes)?;
        self.step(match self.kind.get() {
            "frame" => "frame-write",
            "stage" => "stage-inventory-write",
            "confirm" => "confirm-inventory-write",
            _ => "inventory-write",
        })
    }
    fn sync_file(&self, file: &fs::File) -> std::io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        file.sync_all()?;
        let is_confirmation = fs::metadata(self.root.join(DIRECTORY).join("0003.json"))
            .is_ok_and(|m| m.ino() == file.metadata().unwrap().ino());
        self.step(if is_confirmation {
            "confirmation-file"
        } else if self.kind.get() == "frame" {
            "frame-file"
        } else {
            "inventory-file"
        })
    }
    fn link(&self, source: &Path, target: &Path) -> std::io::Result<()> {
        fs::hard_link(source, target)?;
        self.step("frame-link")
    }
    fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
        let event = if path.ends_with(DIRECTORY) {
            "frame-dir"
        } else {
            match self.kind.get() {
                "stage" => "stage-inventory-dir",
                "confirm" => "confirm-inventory-dir",
                _ => "inventory-dir",
            }
        };
        if self.fail && event == self.cut {
            return self.step(event);
        }
        crate::platform::sync_directory(path)?;
        self.step(event)
    }
    fn cleanup(&self, temp: tempfile::NamedTempFile) -> std::io::Result<()> {
        self.events.borrow_mut().push("cleanup");
        temp.close()
    }
}

fn check_publication_budget(
    mode: u8,
    root: &Path,
    owner: &Path,
    reporting: super::super::service::NativeReporting<'_>,
    mut request: types::Request,
) {
    reporting.prepare(&request).unwrap();
    let intent = reporting
        .lookup("prepare")
        .unwrap()
        .intent
        .unwrap()
        .reference()
        .unwrap();
    request.request_id = "claim".into();
    request.expected_revision = 2;
    request.operation = Operation::Claim(IntentSelector {
        intent_ref: intent.clone(),
    });
    let cut = match mode {
        60 => "inventory-temp",
        61 | 74 => "inventory-write",
        62 => "inventory-file",
        63 => "inventory-dir",
        64 => "frame-temp",
        65 => "frame-write",
        66 => "frame-file",
        67 => "frame-link",
        68 => "frame-dir",
        69 => "stage-inventory-write",
        70 => "stage-inventory-dir",
        71 => "confirmation-file",
        72 | 73 => "confirm-inventory-dir",
        _ => unreachable!(),
    };
    let io = PublicationCutIo {
        root: root.into(),
        cut,
        fail: matches!(mode, 73 | 74),
        stopped: Arc::new(AtomicBool::new(false)),
        kind: std::cell::Cell::new("inventory"),
        events: Default::default(),
        temps: Default::default(),
    };
    let result =
        reporting.claim_with_budget_io(&request, Some(&budget(5000, io.stopped.clone())), &io);
    assert!(matches!(result, Err(e) if e.code() == "native_reporting_cancelled"));
    let events = io.events.borrow();
    let cut_index = events
        .iter()
        .position(|event| *event == cut)
        .expect("cut was not reached");
    assert!(
        events[cut_index + 1..]
            .iter()
            .all(|event| *event == "cleanup")
    );
    assert!(
        io.temps.borrow().iter().all(|path| !path.exists()),
        "owned temp leaked"
    );
    drop(crate::storage::WorkspaceGuard::existing(root, Duration::ZERO).unwrap());
    let inventory = n::parse_json(&fs::read(owner.join("inventory")).unwrap()).unwrap();
    assert_eq!(inventory["reservations"].as_array().unwrap().len(), 1);
    let files = || {
        fs::read_dir(root.join(DIRECTORY))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = files();
    let linked = usize::from(mode >= 67 && mode != 74) + usize::from(matches!(mode, 72 | 73));
    assert_eq!(before.len(), 2 + linked);
    match mode {
        60..=62 | 74 => assert!(reporting.lookup("claim").unwrap().receipt.is_none()),
        70..=72 => {
            let found = reporting.lookup("claim").unwrap();
            assert_eq!(
                found.publication,
                if mode == 72 {
                    types::Publication::Confirmed
                } else {
                    types::Publication::Pending
                }
            );
            if mode != 72 {
                assert_eq!(
                    reporting.pending_request(&intent).unwrap(),
                    Some(request.clone())
                );
                let mut other = request.clone();
                other.request_id = "not-original".into();
                assert!(
                    matches!(reporting.claim(&other), Err(e) if e.code() == "storage_uncertain")
                );
            }
            let recovered = reporting
                .claim_with_budget(
                    &request,
                    Some(&budget(5000, Arc::new(AtomicBool::new(false)))),
                )
                .unwrap();
            assert!(recovered.1.is_none());
            assert_eq!(recovered.0.durability, Durability::Committed);
            assert!(reporting.claim(&request).unwrap().1.is_none());
        }
        _ => {
            assert!(matches!(reporting.lookup("claim"), Err(e) if e.code() == "storage_uncertain"));
            assert!(matches!(reporting.claim(&request), Err(e) if e.code() == "storage_uncertain"));
            assert_eq!(
                files(),
                before,
                "unknown publication was rolled back or advanced"
            );
        }
    }
    eprintln!(
        "J publication cut={cut} mode={mode} events={events:?} later_io=0 linked={linked} permit=none temps=closed"
    );
}

#[test]
fn publication_budget_inventory_callbacks_stop_before_next_phase_and_close_temps() {
    for mode in 60..=64 {
        run_delivery(mode);
    }
    run_delivery(74);
}
#[test]
fn publication_budget_frame_callbacks_keep_unknown_holds_without_late_sync_or_rollback() {
    for mode in 65..=69 {
        run_delivery(mode);
    }
}
#[test]
fn publication_budget_pending_and_committed_claims_recover_exact_data_without_permit() {
    for mode in 70..=72 {
        run_delivery(mode);
    }
}
#[test]
fn publication_budget_uncertain_inventory_replace_fences_live_owner_even_with_visible_confirm() {
    run_delivery(73);
}
impl crate::storage::EvidenceIo for ClaimBoundaryIo {
    fn write(&self, file: &mut fs::File, bytes: &[u8]) -> std::io::Result<()> {
        let v: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        self.confirm.set(
            v["leaves"].as_array().is_some_and(|leaves| {
                if self.pending {
                    leaves.len() == 3
                } else {
                    leaves.len() == 4
                }
            }) && v["holds"] == serde_json::json!([])
                && v["temps"] == serde_json::json!([]),
        );
        file.write_all(bytes)
    }
    fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
        crate::platform::sync_directory(path)?;
        if self.confirm.get() && !path.ends_with(DIRECTORY) {
            if let Some(deadline) = self.deadline {
                thread::sleep(
                    deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(1),
                );
            } else {
                self.stopped.store(true, Ordering::Release);
            }
        }
        Ok(())
    }
}
impl LockHolder {
    fn start(root: PathBuf, stopped: Arc<AtomicBool>, cancel: bool) -> Self {
        let release = Arc::new(AtomicBool::new(false));
        let done = release.clone();
        let (ready, wait) = std::sync::mpsc::sync_channel(0);
        let thread = thread::spawn(move || {
            let _guard =
                crate::storage::WorkspaceGuard::existing(&root, Duration::from_secs(1)).unwrap();
            ready.send(()).unwrap();
            if cancel {
                thread::sleep(Duration::from_millis(50));
                stopped.store(true, Ordering::Release);
            }
            while !done.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(1));
            }
        });
        wait.recv_timeout(Duration::from_secs(2)).unwrap();
        Self {
            release,
            thread: Some(thread),
        }
    }
}
impl Drop for LockHolder {
    fn drop(&mut self) {
        self.release.store(true, Ordering::Release);
        self.thread.take().unwrap().join().unwrap();
    }
}

fn set_initial_status(status: &mut n::wire::Status, mode: u8) {
    if matches!(mode, 10 | 13..=15) {
        status.scheduling.state = "scheduled".into();
        status.scheduling.claim_id = Some("00000000-0000-4000-8000-000000000008".into());
        status.scheduling.runtime_id = Some(prepared().receive.destination.runtime_id);
        status.turn.turn_id = Some("00000000-0000-4000-8000-000000000009".into());
        status.turn.assistant_message_id = Some("msg_controlled_summary".into());
        status.turn.state = if mode == 13 {
            "not_observed"
        } else {
            "observed"
        }
        .into();
    }
    if mode == 11 {
        status.scheduling.state = "blocked".into();
        status.scheduling.reason = Some("automatic_unavailable".into());
    }
    if mode == 14 {
        status.scheduling.state = "unknown".into();
        status.scheduling.reason = Some("owner_lost".into());
        status.turn.state = "unknown".into();
        status.turn.reason = Some("owner_lost".into());
    }
}

fn check_status_transition(
    reporting: &super::super::service::NativeReporting<'_>,
    mut request: types::Request,
    selector: &Selector,
    intent: &ExactRef,
    source: &Path,
    mode: u8,
) {
    let before = reporting.status(intent).unwrap().intent;
    let mut stored = n::parse_json(&fs::read(source).unwrap()).unwrap();
    let mut status: n::wire::Status = serde_json::from_value(stored["status"].clone()).unwrap();
    status.revision += 1;
    match mode {
        10 => status.turn.state = "not_observed".into(),
        11 | 12 => {
            status.scheduling.state = "intent".into();
            status.scheduling.reason = None;
        }
        13 => status.scheduling.state = "claimed".into(),
        14 => {
            status.scheduling.state = "scheduled".into();
            status.scheduling.reason = None;
            status.turn.state = "failed".into();
            status.turn.reason = Some("provider_failed".into());
        }
        15 => {
            // Derived owner-loss view has the same persisted revision and IDs.
            status.revision -= 1;
            status.scheduling.state = "unknown".into();
            status.scheduling.reason = Some("owner_lost".into());
            status.turn.state = "unknown".into();
            status.turn.reason = Some("owner_lost".into());
            status.message_presence = "mismatch".into();
        }
        19 => {
            status.revision -= 1;
            set_initial_status(&mut status, 14);
        }
        _ => unreachable!(),
    }
    status.validate().unwrap();
    stored["status"] = serde_json::to_value(&status).unwrap();
    fs::write(source, encode(&stored).unwrap()).unwrap();
    fs::File::open(source).unwrap().sync_all().unwrap();
    request.request_id = "status-read".into();
    request.expected_revision = 6;
    request.operation = Operation::Reconcile(IntentSelector {
        intent_ref: intent.clone(),
    });
    let read_budget = budget(5000, Arc::new(AtomicBool::new(false)));
    let verified = reporting.reconcile(
        &request,
        selector,
        "00000000-0000-4000-8000-000000000012".into(),
        "00000000-0000-4000-8000-000000000013".into(),
        &read_budget,
    );
    if mode < 14 || mode == 19 {
        assert!(matches!(verified, Err(e) if e.code() == "binding_mismatch"));
        assert_eq!(reporting.status(intent).unwrap().intent, before);
        assert_eq!(
            reporting.lookup(&request.request_id).unwrap().outcome,
            "not_found"
        );
        return;
    }
    let verified = verified.unwrap().unwrap();
    assert_eq!(verified.data().status.as_ref(), Some(&status));
    request.request_id = "status-record".into();
    request.expected_revision = 8;
    request.operation = Operation::Record(RecordOutcome {
        intent_ref: intent.clone(),
        evidence_ref: Some(reference(Domain::Evidence, verified.data()).unwrap()),
        state: RecordState::Received,
    });
    let recorded = reporting
        .record(&request, Some(&verified), &read_budget)
        .unwrap();
    let after = reporting.status(intent).unwrap().intent;
    assert_eq!(after.state, State::Received);
    assert_eq!(after.claim, before.claim);
    assert_eq!(recorded.receipt.outcome, Outcome::Recorded);
    assert!(
        before
            .evidence_refs
            .iter()
            .all(|r| after.evidence_refs.contains(r))
    );
    assert_eq!(after.evidence_refs.len(), before.evidence_refs.len() + 1);
}

#[test]
fn dispatch_successful_channel_callback_source_change_closes_captured_selection() {
    run_delivery(4);
}
#[test]
fn dispatch_readiness_selector_loss_retires_k_domain_and_sends_zero_bytes() {
    run_delivery(75);
}
#[test]
fn matrix_final_reporting_clock_retires_actual_k_domain_before_sample_and_sends_no_bytes() {
    run_delivery(76);
}
#[test]
fn matrix_successful_receive_source_retirement_stops_before_next_callback_or_journal_tail() {
    run_delivery(77);
}
#[test]
fn matrix_successful_receive_retirement_before_tail_skips_all_verification_and_journal_io() {
    run_delivery(78);
}
#[test]
fn matrix_successful_receive_tail_clock_retirement_preserves_claim_without_received_record() {
    run_delivery(79);
}
#[test]
fn matrix_live_legacy_reporting_scoped_receive_and_verification_commits_received() {
    run_delivery(0);
}

#[test]
fn matrix_reporting_caller_provision_selector_loss_denies_before_reporting_callbacks() {
    use super::super::service::{ReportingCaller, ReportingHost};
    use std::{cell::Cell, rc::Rc};
    struct ConstructorHost(Rc<Cell<usize>>);
    impl ReportingHost for ConstructorHost {
        fn now_unix_ms(&self) -> Result<u64> {
            self.0.set(self.0.get() + 1);
            Err(crate::Error("matrix_unexpected_reporting_callback"))
        }
        fn authorize(&self, _: &types::Request, _: bool) -> Result<()> {
            self.0.set(self.0.get() + 1);
            Err(crate::Error("matrix_unexpected_reporting_callback"))
        }
        fn authorize_read(&self, _: Option<&ExactRef>) -> Result<()> {
            self.0.set(self.0.get() + 1);
            Err(crate::Error("matrix_unexpected_reporting_callback"))
        }
        fn owner_generation(&self) -> Result<String> {
            self.0.set(self.0.get() + 1);
            Err(crate::Error("matrix_unexpected_reporting_callback"))
        }
        fn current(&self, _: &str) -> Result<()> {
            self.0.set(self.0.get() + 1);
            Err(crate::Error("matrix_unexpected_reporting_callback"))
        }
    }
    crate::coordination::native::with_reporting_fixture(|root, caller, query, _| {
        let calls = Rc::new(Cell::new(0));
        let unit = budget(5000, Arc::new(AtomicBool::new(false)));
        // This is the actual ReportingCaller constructor over the real legacy K
        // fixture, not an injected denied facade or malformed query.
        let positive = ReportingCaller::provision_with_budget(
            root,
            caller,
            query.clone(),
            Box::new(ConstructorHost(calls.clone())),
            Some(&unit),
        )
        .unwrap();
        drop(positive);
        assert_eq!(calls.get(), 0);
        let path = caller.domain.selected_path().to_owned();
        let saved = path.with_extension("matrix-reporting-saved");
        fs::rename(&path, &saved).unwrap();
        unit.check().unwrap();
        assert_eq!(
            ReportingCaller::provision_with_budget(
                root,
                caller,
                query.clone(),
                Box::new(ConstructorHost(calls.clone())),
                Some(&unit)
            )
            .err()
            .unwrap()
            .code(),
            "scope_guard_retired"
        );
        fs::rename(saved, path).unwrap();
        assert_eq!(
            ReportingCaller::provision_with_budget(
                root,
                caller,
                query,
                Box::new(ConstructorHost(calls.clone())),
                Some(&unit)
            )
            .err()
            .unwrap()
            .code(),
            "scope_guard_retired"
        );
        unit.check().unwrap();
        assert_eq!(calls.get(), 0);
    });
}
#[test]
fn dispatch_successful_channel_callback_changing_actual_guarded_k_basis_sends_zero_bytes() {
    run_delivery(16);
}
#[test]
fn dispatch_successful_authorize_callback_crossing_grant_expiry_sends_zero_bytes() {
    run_delivery(5);
}
#[test]
fn dispatch_fresh_clock_after_last_k_callback_rechecks_captured_grant_expiry() {
    run_delivery(17);
}
#[test]
fn dispatch_owner_selection_revoked_by_last_k_clock_callback_sends_zero_bytes() {
    run_delivery(18);
}
#[test]
fn dispatch_final_guard_contention_stop_is_preemptible_without_settlement_lock_waits() {
    run_delivery(6);
}
#[test]
fn dispatch_final_guard_contention_uses_original_deadline_without_renewal() {
    run_delivery(7);
}
#[test]
fn dispatch_ack_with_contended_settlement_and_stop_retains_claim_for_explicit_read() {
    run_delivery(8);
}
#[test]
fn lost_ack_found_lookup_with_status_error_recovers_receipt_despite_retained_source_status() {
    run_delivery(9);
}
#[test]
fn unix_reconcile_higher_revision_cannot_unobserve_turn() {
    run_delivery(10);
}
#[test]
fn unix_reconcile_higher_revision_cannot_unblock_preclaim_delivery() {
    run_delivery(11);
}
#[test]
fn unix_reconcile_higher_revision_cannot_revert_waiting_idle_to_intent() {
    run_delivery(12);
}
#[test]
fn unix_reconcile_higher_revision_cannot_revert_scheduled_to_claimed() {
    run_delivery(13);
}
#[test]
fn unix_reconcile_owner_loss_unknown_accepts_authoritative_terminal_proof() {
    run_delivery(14);
}
#[test]
fn unix_reconcile_derived_owner_loss_unknown_preserves_observation_and_received_history() {
    run_delivery(15);
}
#[test]
fn unix_reconcile_same_revision_owner_loss_cannot_invent_claim_or_turn_ids() {
    run_delivery(19);
}

struct ReconcileTest<'a> {
    root: &'a Path,
    peer: &'a Peer,
    authorizations: std::rc::Rc<std::cell::Cell<usize>>,
    stopped: Arc<AtomicBool>,
}
fn check_reconcile_preemption(
    mode: u8,
    reporting: &super::super::service::NativeReporting<'_>,
    mut request: types::Request,
    selector: &Selector,
    intent: &ExactRef,
    context: ReconcileTest<'_>,
) {
    use crate::storage::EvidenceIo;
    struct StopStage<'a>(
        Arc<AtomicBool>,
        &'a std::cell::Cell<Option<Instant>>,
        std::cell::Cell<bool>,
    );
    impl EvidenceIo for StopStage<'_> {
        fn write(&self, file: &mut fs::File, bytes: &[u8]) -> std::io::Result<()> {
            let v: serde_json::Value = serde_json::from_slice(bytes).unwrap();
            self.2.set(
                v["leaves"]
                    .as_array()
                    .is_some_and(|leaves| leaves.len() == 5)
                    && v["holds"] == serde_json::json!([])
                    && v["temps"] == serde_json::json!([]),
            );
            file.write_all(bytes)
        }
        fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
            crate::platform::sync_directory(path)?;
            if self.2.get() {
                self.1.set(Some(Instant::now()));
                self.0.store(true, Ordering::Release);
            }
            Ok(())
        }
    }
    let claim = request.clone();
    request.request_id = "budgeted-reconcile".into();
    request.expected_revision = 4;
    request.operation = Operation::Reconcile(IntentSelector {
        intent_ref: intent.clone(),
    });
    let snapshot = || {
        fs::read_dir(context.root.join(DIRECTORY))
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (e.file_name(), fs::read(e.path()).unwrap())
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = snapshot();
    let calls = context.authorizations.get();
    if matches!(mode, 30 | 34) {
        context.stopped.store(true, Ordering::Release);
    }
    let holder = if matches!(mode, 31 | 32 | 35) {
        Some(LockHolder::start(
            context.root.into(),
            context.stopped.clone(),
            mode != 32,
        ))
    } else {
        None
    };
    let budget = budget(if mode == 32 { 350 } else { 2000 }, context.stopped.clone());
    let start = Instant::now();
    let stopped_at = std::cell::Cell::new(None);
    let result = if matches!(mode, 34 | 35) {
        request.operation = Operation::Record(RecordOutcome {
            intent_ref: intent.clone(),
            evidence_ref: None,
            state: RecordState::Unknown,
        });
        reporting.record(&request, None, &budget).map(|_| None)
    } else {
        reporting.reconcile_with_io(
            &request,
            selector,
            "00000000-0000-4000-8000-000000000012".into(),
            "00000000-0000-4000-8000-000000000013".into(),
            &budget,
            &StopStage(
                context.stopped.clone(),
                &stopped_at,
                std::cell::Cell::new(false),
            ),
        )
    };
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("preempted reconcile succeeded"),
    };
    assert_eq!(
        error.code(),
        if mode == 32 {
            "native_reporting_deadline"
        } else {
            "native_reporting_cancelled"
        }
    );
    // The source read and durable stage precede the injected stop. Bound the
    // response to stop, not unrelated filesystem latency before it is raised.
    assert!(stopped_at.get().unwrap_or(start).elapsed() < Duration::from_millis(750));
    drop(holder);
    if matches!(mode, 30 | 34 | 35) {
        assert_eq!(context.authorizations.get(), calls);
    }
    if mode != 33 {
        assert_eq!(context.peer.bytes.load(Ordering::SeqCst), 0);
        assert_eq!(context.peer.connections.load(Ordering::SeqCst), 0);
    }
    if mode != 33 {
        assert_eq!(snapshot(), before);
        assert_eq!(
            reporting.lookup(&request.request_id).unwrap().outcome,
            "not_found"
        );
    } else {
        assert_eq!(
            reporting.lookup(&request.request_id).unwrap().publication,
            types::Publication::Pending
        );
        assert_eq!(
            reporting.pending_request(intent).unwrap(),
            Some(request.clone())
        );
        let retained = snapshot();
        let mut other = request.clone();
        other.request_id = "cannot-append-past".into();
        let fresh = || {
            super::CallBudget::new(
                Instant::now() + Duration::from_secs(2),
                Arc::new(AtomicBool::new(false)),
            )
            .unwrap()
        };
        let result = reporting.reconcile(
            &other,
            selector,
            "00000000-0000-4000-8000-000000000012".into(),
            "00000000-0000-4000-8000-000000000013".into(),
            &fresh(),
        );
        assert!(matches!(result, Err(e) if e.code() == "storage_uncertain"));
        assert_eq!(snapshot(), retained);
        assert!(
            reporting
                .reconcile(
                    &request,
                    selector,
                    "00000000-0000-4000-8000-000000000012".into(),
                    "00000000-0000-4000-8000-000000000013".into(),
                    &fresh()
                )
                .unwrap()
                .is_none()
        );
        assert_eq!(
            reporting.lookup(&request.request_id).unwrap().publication,
            types::Publication::Confirmed
        );
    }
    assert_eq!(
        reporting.status(intent).unwrap().intent.state,
        State::Claimed
    );
    assert!(reporting.claim(&claim).unwrap().1.is_none());
    assert_eq!(
        context.peer.requests.load(Ordering::SeqCst),
        usize::from(mode == 33)
    );
}

#[test]
fn reconcile_already_stopped_has_no_callbacks_locks_or_writes() {
    run_delivery(30);
}
#[test]
fn reconcile_source_stop_or_deadline_before_publication_keeps_claim_without_guard_or_write() {
    run_delivery(50);
    run_delivery(51);
}
#[test]
fn reconcile_exact_binding_forged_reply_and_opaque_native_source_cannot_mint_proof() {
    for mode in 52..=54 {
        run_delivery(mode);
    }
}
#[test]
fn reconcile_not_found_never_receives_or_erases_claim() {
    run_delivery(55);
}
#[test]
fn reconcile_pending_verified_proof_confirms_only_original_under_historical_authority() {
    run_delivery(56);
}
#[test]
fn reconcile_cancel_during_guard_contention_uses_same_budget() {
    run_delivery(31);
}
#[test]
fn reconcile_deadline_during_guard_contention_is_not_renewed() {
    run_delivery(32);
}
#[test]
fn reconcile_stage_preemption_retains_exact_original_confirmation_fence() {
    run_delivery(33);
}
#[test]
fn reconcile_outcome_settlement_already_stopped_has_no_callbacks_or_writes() {
    run_delivery(34);
}
#[test]
fn reconcile_outcome_settlement_contention_stop_uses_same_budget() {
    run_delivery(35);
}
#[test]
fn dispatch_k_source_callback_crossing_source_expiry_sends_zero_bytes() {
    run_delivery(21);
}
#[test]
fn dispatch_k_source_callback_at_inclusive_source_end_sends_once() {
    run_delivery(20);
}
#[test]
fn dispatch_k_material_window_has_useful_nonzero_lease() {
    run_delivery(22);
}
