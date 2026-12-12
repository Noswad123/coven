//! Test-only observations. Environment selects measurements, never authority.
use serde::Serialize;
use std::{
    io::{Read, Write},
    sync::{Mutex, OnceLock},
};

const LIMIT: usize = 1536;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Normal,
    IpcStop,
    Metadata,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Metric {
    Provision,
    RunReturn,
    ActiveObserved,
    ControlUnit,
    Apply,
    SemanticSetup,
    SemanticRequest,
    ImportBundle,
    Verify,
    Import,
    Checkpoint,
    SemanticCompleted,
    TerminalReport,
    ResourceJoin,
    ControllerReaped,
    StopRequest,
    ParentIpcShutdownInitiated,
    ParentIpcShutdownCompleted,
    GateClose,
    NativeCleanup,
    GlobalStopWait,
    Reporting,
    MetadataOperation,
    SampleOutcome,
    NotStarted,
    Go,
    NativeWait,
    ObservationThreshold,
    NativeTermination,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Ok,
    Error,
    Unknown,
    HarnessError,
    Refused,
    StorageLimit,
    Received,
    Threshold,
    SupportExpired,
    NotStarted,
    Stopped,
    Suppressed,
    StoppedUnknown,
    Censored,
}
#[derive(Serialize)]
struct Row {
    version: u8,
    sample: u32,
    pid: u32,
    child: bool,
    kind: Kind,
    metric: Metric,
    detail: u16,
    start_us: u64,
    end_us: u64,
    duration_us: u64,
    status: Status,
}
struct Config {
    sample: u32,
    origin: u64,
    kind: Kind,
    child: bool,
    entry: u64,
    ready: std::sync::atomic::AtomicBool,
    rows: Mutex<Vec<Row>>,
    dropped: Mutex<u64>,
}
fn absolute_us() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) },
        0
    );
    u64::try_from(time.tv_sec).unwrap() * 1_000_000 + u64::try_from(time.tv_nsec).unwrap() / 1000
}
fn config() -> Option<&'static Config> {
    static CONFIG: OnceLock<Option<Config>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let flag = std::env::var_os("COVEN_T_LOAD_MEASUREMENT")?;
            assert_eq!(flag, "1");
            assert!(std::env::var_os("COVEN_T_PHASE_TIMING").is_none());
            assert_eq!(std::env::var("COVEN_K_WITNESS_BACKEND").unwrap(), "append");
            assert_eq!(std::env::var("COVEN_T_OWNERSHIP_LOG_SYNC").unwrap(), "all");
            let sample = std::env::var("COVEN_T_LOAD_SAMPLE")
                .unwrap()
                .parse::<u32>()
                .unwrap();
            assert!((1..=27).contains(&sample));
            let origin = std::env::var("COVEN_T_LOAD_ORIGIN_US")
                .unwrap()
                .parse::<u64>()
                .unwrap();
            assert!(
                origin > 0 && origin <= absolute_us() && absolute_us() - origin < 86_400_000_000
            );
            let kind = match std::env::var("COVEN_T_LOAD_KIND").unwrap().as_str() {
                "normal" => Kind::Normal,
                "ipc_stop" => Kind::IpcStop,
                "metadata" => Kind::Metadata,
                _ => panic!("invalid load kind"),
            };
            Some(Config {
                sample,
                origin,
                kind,
                child: std::env::var_os("COVEN_T_CONTROLLED_CHILD").is_some(),
                entry: absolute_us() - origin,
                ready: std::sync::atomic::AtomicBool::new(false),
                rows: Mutex::new(Vec::with_capacity(LIMIT)),
                dropped: Mutex::new(0),
            })
        })
        .as_ref()
}
pub(crate) fn enabled() -> bool {
    config().is_some()
}
pub(crate) fn kind() -> Option<Kind> {
    config().map(|c| c.kind)
}
pub(crate) fn now() -> Option<u64> {
    config().map(|c| absolute_us() - c.origin)
}
pub(crate) fn record(metric: Metric, detail: u16, start: Option<u64>, status: Status) {
    record_interval(metric, detail, start, now(), status);
}
pub(crate) fn record_interval(
    metric: Metric,
    detail: u16,
    start: Option<u64>,
    end: Option<u64>,
    status: Status,
) {
    if let (Some(c), Some(start), Some(end)) = (config(), start, end) {
        let mut rows = c.rows.lock().unwrap_or_else(|e| e.into_inner());
        if rows.len() < LIMIT {
            rows.push(Row {
                version: 1,
                sample: c.sample,
                pid: std::process::id(),
                child: c.child,
                kind: c.kind,
                metric,
                detail,
                start_us: start,
                end_us: end,
                duration_us: end.saturating_sub(start),
                status,
            });
        } else {
            *c.dropped.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        }
    }
}
pub(crate) fn event(metric: Metric, status: Status) {
    record(metric, 0, now(), status);
}
pub(crate) fn first_point(metric: Metric) -> Option<u64> {
    config().and_then(|c| {
        c.rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|r| r.metric == metric)
            .map(|r| r.start_us)
    })
}
pub(crate) fn last_status(metric: Metric) -> Option<Status> {
    config().and_then(|c| {
        c.rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .rev()
            .find(|r| r.metric == metric)
            .map(|r| r.status)
    })
}
pub(crate) fn classify_stop(result: &serde_json::Value) -> Status {
    if result["stop_issued"] != true || !result["measurement_parent_error"].is_null() {
        return Status::Error;
    }
    let (Some(request), Some(ipc), Some(child)) = (
        result["stop_request_us"].as_u64(),
        result["parent_ipc_shutdown_initiated_us"].as_u64(),
        result["child_gate_close_us"].as_u64(),
    ) else {
        return Status::Error;
    };
    if ipc < request || child < ipc {
        return Status::Error;
    }
    if result["parent_ipc_shutdown_succeeded"] != true {
        return Status::Error;
    }
    if !result["parent_ipc_shutdown_completed_us"]
        .as_u64()
        .is_some_and(|end| end >= ipc)
    {
        return Status::Unknown;
    }
    if result["cleanup_present"] != true
        || result["cleanup_joined"] != true
        || result["resource_joined"] != true
        || result["local_reaped"] != true
    {
        return Status::Unknown;
    }
    match result["cleanup_unknown"].as_bool() {
        Some(false) => Status::Stopped,
        Some(true) => Status::StoppedUnknown,
        None => Status::Unknown,
    }
}
pub(crate) fn stop_evidence(result: &serde_json::Value) {
    if let Some(c) = config() {
        let mut fields = serde_json::json!({"sample":c.sample});
        for name in [
            "stop_issued",
            "stop_request_us",
            "parent_ipc_shutdown_initiated_us",
            "parent_ipc_shutdown_completed_us",
            "parent_ipc_shutdown_succeeded",
            "child_gate_close_us",
            "cleanup_present",
            "cleanup_joined",
            "cleanup_unknown",
            "resource_joined",
            "local_reaped",
        ] {
            fields[name] = result[name].clone();
        }
        eprintln!("COVEN_LOAD_STOP {fields}");
    }
}
#[test]
fn load_stop_classification_requires_target_and_positive_cleanup_witnesses() {
    let valid = serde_json::json!({"stop_issued":true,"stop_request_us":10,"parent_ipc_shutdown_initiated_us":11,"parent_ipc_shutdown_completed_us":15,"parent_ipc_shutdown_succeeded":true,"child_gate_close_us":12,"cleanup_present":true,"cleanup_joined":true,"cleanup_unknown":false,"resource_joined":true,"local_reaped":true,"measurement_parent_error":null,"error":"expected_cancellation"});
    assert_eq!(classify_stop(&valid), Status::Stopped);
    for field in [
        "stop_issued",
        "cleanup_present",
        "cleanup_joined",
        "resource_joined",
        "local_reaped",
        "parent_ipc_shutdown_succeeded",
    ] {
        let mut bad = valid.clone();
        bad[field] = serde_json::json!(false);
        assert!(
            !matches!(
                classify_stop(&bad),
                Status::Stopped | Status::StoppedUnknown
            ),
            "{field}"
        );
    }
    let pretarget = serde_json::json!({"error":"pre_stop_failure","local_reaped":true});
    assert_eq!(classify_stop(&pretarget), Status::Error);
    let mut early = valid.clone();
    early["child_gate_close_us"] = serde_json::json!(9);
    assert_eq!(classify_stop(&early), Status::Error);
    let mut before_shutdown = valid.clone();
    before_shutdown["parent_ipc_shutdown_initiated_us"] = serde_json::json!(13);
    assert_eq!(
        classify_stop(&before_shutdown),
        Status::Error,
        "child gate closed after request but BEFORE IPC shutdown initiation"
    );
    // A genuine child response may precede the shutdown syscall's return.
    assert_eq!(classify_stop(&valid), Status::Stopped);
    let mut native_unknown = valid.clone();
    native_unknown["cleanup_unknown"] = serde_json::json!(true);
    assert_eq!(classify_stop(&native_unknown), Status::StoppedUnknown);
    native_unknown
        .as_object_mut()
        .unwrap()
        .remove("cleanup_unknown");
    assert_eq!(classify_stop(&native_unknown), Status::Unknown);
}
pub(crate) fn point_at(metric: Metric, at: Option<u64>, status: Status) {
    if let (Some(c), Some(at)) = (config(), at) {
        let mut rows = c.rows.lock().unwrap_or_else(|e| e.into_inner());
        if rows.len() < LIMIT {
            rows.push(Row {
                version: 1,
                sample: c.sample,
                pid: std::process::id(),
                child: c.child,
                kind: c.kind,
                metric,
                detail: 0,
                start_us: at,
                end_us: at,
                duration_us: 0,
                status,
            });
        } else {
            *c.dropped.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        }
    }
}
pub(crate) struct Span {
    metric: Metric,
    detail: u16,
    start: Option<u64>,
    status: Status,
}
impl Span {
    pub(crate) fn new(metric: Metric, detail: u16) -> Self {
        Self {
            metric,
            detail,
            start: now(),
            status: Status::Error,
        }
    }
    pub(crate) fn finish(&mut self, status: Status) {
        self.status = status;
    }
}
impl Drop for Span {
    fn drop(&mut self) {
        record(
            self.metric,
            self.detail,
            self.start,
            if std::thread::panicking() {
                Status::HarnessError
            } else {
                self.status
            },
        );
    }
}
pub(crate) fn classify(code: &str) -> Status {
    if code == "storage_limit" {
        Status::StorageLimit
    } else {
        Status::Error
    }
}
pub(crate) fn forward(command: &mut std::process::Command) {
    if let Some(c) = config() {
        command
            .env("COVEN_T_LOAD_MEASUREMENT", "1")
            .env("COVEN_T_LOAD_SAMPLE", c.sample.to_string())
            .env("COVEN_T_LOAD_ORIGIN_US", c.origin.to_string())
            .env(
                "COVEN_T_LOAD_KIND",
                match c.kind {
                    Kind::Normal => "normal",
                    Kind::IpcStop => "ipc_stop",
                    Kind::Metadata => "metadata",
                },
            );
    }
}
pub(crate) struct Session;
pub(crate) fn session() -> Option<Session> {
    config().map(|_| Session)
}
impl Drop for Session {
    fn drop(&mut self) {
        if let Some(c) = config() {
            if std::thread::panicking() {
                event(Metric::SampleOutcome, Status::HarnessError);
            }
            if !c.child && !c.ready.load(std::sync::atomic::Ordering::Acquire) {
                record(
                    Metric::Provision,
                    0,
                    Some(c.entry),
                    if std::thread::panicking() {
                        Status::HarnessError
                    } else {
                        Status::Error
                    },
                );
            }
            let rows = std::mem::take(&mut *c.rows.lock().unwrap_or_else(|e| e.into_inner()));
            let mut stderr = std::io::stderr().lock();
            let mut bytes = 0usize;
            for row in rows {
                let encoded = serde_json::to_string(&row).unwrap();
                if bytes + encoded.len() > 512 * 1024 {
                    *c.dropped.lock().unwrap_or_else(|e| e.into_inner()) += 1;
                    continue;
                }
                bytes += encoded.len();
                let _ = writeln!(stderr, "COVEN_LOAD {encoded}");
            }
            let dropped = *c.dropped.lock().unwrap_or_else(|e| e.into_inner());
            let _ = writeln!(
                stderr,
                "COVEN_LOAD_END {{\"sample\":{},\"pid\":{},\"dropped\":{},\"bytes\":{}}}",
                c.sample,
                std::process::id(),
                dropped,
                bytes
            );
        }
    }
}
pub(crate) fn ready_go() -> crate::Result<()> {
    let Some(c) = config() else {
        return Ok(());
    };
    assert!(!c.child);
    assert!(
        !c.ready.swap(true, std::sync::atomic::Ordering::AcqRel),
        "GO is single-use"
    );
    record(Metric::Provision, 0, Some(c.entry), Status::Ok);
    println!(
        "COVEN_LOAD_READY {{\"sample\":{},\"ready_us\":{}}}",
        c.sample,
        absolute_us() - c.origin
    );
    std::io::stdout().flush()?;
    let mut input = std::io::stdin().lock().take(32);
    let mut line = Vec::new();
    loop {
        let mut byte = [0];
        if input.read(&mut byte)? == 0 {
            return Err(crate::Error("load_go_missing"));
        }
        line.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
    }
    crate::error::require(
        line == format!("GO {}\n", c.sample).as_bytes(),
        "load_go_invalid",
    )?;
    event(Metric::Go, Status::Ok);
    Ok(())
}
// The metadata stream alone emits a bounded observer notice before blocking I/O.
pub(crate) fn metadata_start(detail: u16, logical_at_ms: u64, approval_through_ms: u64) {
    if let Some(c) = config() {
        eprintln!(
            "COVEN_LOAD_START {{\"sample\":{},\"pid\":{},\"operation\":{},\"start_us\":{},\"logical_at_ms\":{},\"approval_from_ms\":10,\"approval_through_ms\":{}}}",
            c.sample,
            std::process::id(),
            detail,
            absolute_us() - c.origin,
            logical_at_ms,
            approval_through_ms
        );
    }
}
pub(crate) fn metadata_end(detail: u16, end_us: Option<u64>, status: Status) {
    if let (Some(c), Some(end)) = (config(), end_us) {
        eprintln!(
            "COVEN_LOAD_OP_END {}",
            serde_json::json!({"sample":c.sample,"pid":std::process::id(),"operation":detail,"end_us":end,"status":status})
        );
    }
}
pub(crate) fn supervisor_stop_requested() -> bool {
    config().is_some_and(|c| !c.child && std::path::Path::new("load-stop").is_file())
}
