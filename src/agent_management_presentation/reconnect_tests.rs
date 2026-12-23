use super::*;

#[test]
fn retry_policy_is_closed_and_backoff_caps_without_exhaustion() {
    let mut backoff = Backoff::default();
    for millis in [250, 500, 1000, 2000, 4000, 5000, 5000, 5000] {
        assert_eq!(backoff.next(false), Duration::from_millis(millis));
    }
    assert_eq!(backoff.next(true), Duration::from_millis(250));
    assert_eq!(backoff.next(false), Duration::from_millis(500));
    for code in [
        "timeout",
        "incomplete_response",
        "connection_unavailable",
        "view_busy",
        "view_lease_expired",
        REFRESH_NEEDED,
    ] {
        assert!(retryable(&Failure::new(code)), "{code}");
    }
    for code in [
        "io_error",
        "endpoint_replaced",
        "unsafe_endpoint",
        "schema_error",
        "unsupported_protocol",
        "integration_view_schema_error",
        "view_rejected",
        "presentation_projection_error",
        "interrupted",
        "unknown",
    ] {
        assert!(!retryable(&Failure::new(code)), "{code}");
    }
}

#[test]
fn backoff_reset_requires_five_seconds_between_actual_publication_acks() {
    let endpoint = socket::Endpoint {
        selected: "unused".into(),
        resolved: "unused".into(),
        device: 0,
        inode: 0,
    };
    let health = health::PublisherHealth::default();
    health.attempt();
    let mut attempt = Attempt {
        endpoint: &endpoint,
        health: &health,
        first_ack: None,
        sustained: false,
    };
    assert!(!attempt.sustained); // A successful open is not publication.
    attempt.ack();
    assert!(!attempt.sustained);
    attempt.first_ack = Some(Instant::now() - Duration::from_secs(5));
    assert!(!attempt.sustained); // Elapsed wall time alone does not reset backoff.
    attempt.ack();
    assert!(attempt.sustained);
}

#[test]
fn normal_validators_only_expose_exact_phase_specific_rejections() {
    let error = |code| {
        serde_json::to_vec(&json!({"id":"id","error":{"code":code,"message":"private"}})).unwrap()
    };
    assert_eq!(
        wire::normal_opened(&error("integration_view_busy"), "id")
            .unwrap_err()
            .code,
        "view_busy"
    );
    assert_eq!(
        wire::opened(&error("integration_view_busy"), "id")
            .unwrap_err()
            .code,
        "view_rejected"
    );
    assert_eq!(
        wire::normal_opened(&error("integration_view_lease_invalid_or_expired"), "id")
            .unwrap_err()
            .code,
        "view_rejected"
    );
    for code in [
        "integration_view_lease_invalid_or_expired",
        "VIEW_LEASE_EXPIRED",
        "view_lease_expired",
        "view_busy",
        "integration_view_busy",
        "other",
    ] {
        let expected = if code == "integration_view_lease_invalid_or_expired" {
            "view_lease_expired"
        } else {
            "view_rejected"
        };
        assert_eq!(
            wire::normal_replaced(&error(code), "id", "e", 1)
                .unwrap_err()
                .code,
            expected
        );
        assert_eq!(
            wire::normal_polled(&error(code), "id", "e", 1)
                .unwrap_err()
                .code,
            expected
        );
        assert_eq!(
            wire::normal_closed(&error(code), "id").unwrap_err().code,
            expected
        );
    }
    assert_eq!(
        wire::normal_opened(&error("integration_view_busy"), "wrong")
            .unwrap_err()
            .code,
        "integration_view_schema_error"
    );
}

#[test]
fn normal_naming_keeps_transport_and_closed_envelope_failures_typed() {
    let endpoint = socket::Endpoint {
        selected: "unused".into(),
        resolved: "unused".into(),
        device: 0,
        inode: 0,
    };
    for bytes in [
        b"{".as_slice(),
        br#"{"id":"id","id":"id","result":{"type":"session_snapshot","snapshot":{}}}"#,
        br#"{"id":"other","result":{"type":"session_snapshot","snapshot":{}}}"#,
        br#"{"id":"id","result":{"type":"session_snapshot","snapshot":false}}"#,
        br#"{"id":"id","result":null}"#,
        br#"{"id":"id","error":{"code":"private","message":false}}"#,
    ] {
        let reply = || {
            Ok(socket::Reply {
                payload: bytes.to_vec(),
                request_id: "id".into(),
                endpoint: endpoint.clone(),
            })
        };
        assert_eq!(
            naming_response(reply(), &endpoint, "session_snapshot", true)
                .unwrap_err()
                .code,
            "integration_view_schema_error"
        );
    }
    for code in [
        "endpoint_replaced",
        "unsafe_endpoint",
        "timeout",
        "io_error",
    ] {
        assert_eq!(
            naming_response(Err(Failure::new(code)), &endpoint, "session_snapshot", true)
                .unwrap_err()
                .code,
            code
        );
        assert_eq!(
            naming_response(
                Err(Failure::new(code)),
                &endpoint,
                "session_snapshot",
                false
            )
            .unwrap_err()
            .code,
            REFRESH_NEEDED
        );
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::{fs::PermissionsExt, net::UnixListener},
    };

    struct Shutdown<'a> {
        stop: &'a Stop,
        server: &'a AtomicBool,
    }
    impl Drop for Shutdown<'_> {
        fn drop(&mut self) {
            self.stop.0.store(true, Ordering::Release);
            self.server.store(true, Ordering::Release);
        }
    }

    fn projection() -> Value {
        json!({"contract":"coven.normal-observations.v1","server_epoch":"core",
            "authorization":"none","omitted_observations":0,"retired_native_observations":0,
            "_publisher_names":[],"_publisher_current":[],"observations":[{
                "observation_id":"b".repeat(64),"provider":"codex","origin":"v1_receipt",
                "capability":"reference_only","reported_state":"unknown","freshness":"historical","age_ms":null}]})
    }

    fn descriptor(epoch: Value) -> Value {
        json!({"type":"session_snapshot","snapshot":{"version":"fixture","protocol":18,
            "integration_views":{"version":1,"supported_versions":[1,2,3],
                "sources":[{"id":"agents","epoch":epoch}]}}})
    }

    // Every connection is a real private UDS exchange, with bounded fixture IO
    // and teardown even if an assertion unwinds the scoped test threads.
    fn fixture(
        mut respond: impl FnMut(&Value, &Mutex<Value>, &Stop, &str) -> Option<Value> + Send,
    ) -> (Value, Vec<Value>, Value) {
        fixture_controlled(
            |request, context| respond(request, context.shared, context.stop, context.path),
            |_| {},
        )
    }

    struct Controls<'a> {
        shared: &'a Mutex<Value>,
        stop: &'a Stop,
        path: &'a str,
        naming: &'a AtomicU64,
        health: &'a health::PublisherHealth,
    }

    fn fixture_controlled(
        mut respond: impl FnMut(&Value, &Controls<'_>) -> Option<Value> + Send,
        mut tick: impl FnMut(&Controls<'_>) + Send,
    ) -> (Value, Vec<Value>, Value) {
        let root = tempfile::Builder::new()
            .prefix("r")
            .rand_bytes(3)
            .tempdir()
            .unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let directory = std::fs::File::open(root.path()).unwrap();
        let path = root.path().canonicalize().unwrap().join("s");
        // Linux's fd alias keeps even a long disk-backed TMPDIR within sun_path.
        #[cfg(target_os = "linux")]
        let path = {
            use std::os::fd::AsRawFd;
            if path.as_os_str().len() >= 100 {
                std::path::PathBuf::from(format!("/proc/self/fd/{}/s", directory.as_raw_fd()))
            } else {
                path
            }
        };
        let listener = UnixListener::bind(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let shared = Mutex::new(projection());
        let stop = Stop(AtomicBool::new(false));
        let server_stop = AtomicBool::new(false);
        let naming = AtomicU64::new(0);
        let health = health::PublisherHealth::default();
        let trace = Mutex::new(Vec::new());
        let (send, receive) = mpsc::sync_channel(1);
        let report = thread::scope(|scope| {
            let _shutdown = Shutdown {
                stop: &stop,
                server: &server_stop,
            };
            let server = scope.spawn(|| {
                let context = Controls {
                    shared: &shared,
                    stop: &stop,
                    path: path.to_str().unwrap(),
                    naming: &naming,
                    health: &health,
                };
                let end = Instant::now() + Duration::from_secs(12);
                while !server_stop.load(Ordering::Acquire) && Instant::now() < end {
                    tick(&context);
                    let mut stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        Err(error) => panic!("{error}"),
                    };
                    stream
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    stream
                        .set_write_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let mut line = String::new();
                    if BufReader::new(stream.try_clone().unwrap())
                        .read_line(&mut line)
                        .unwrap()
                        == 0
                    {
                        continue;
                    }
                    let request: Value = serde_json::from_str(&line).unwrap();
                    trace.lock().unwrap().push(request.clone());
                    if let Some(response) = respond(&request, &context) {
                        let mut response = response;
                        if response.get("id").is_none() {
                            response["id"] = request["id"].clone();
                        }
                        // Cancellation may legitimately abandon an already accepted connection.
                        let _ = writeln!(stream, "{response}");
                    }
                }
                stop.0.store(true, Ordering::Release);
            });
            let worker = scope.spawn(|| {
                let report = worker_report(
                    &PresentationRequest {
                        socket: path.to_str().unwrap().into(),
                        source: "agents".into(),
                    },
                    &shared,
                    &stop,
                    &naming,
                    &health,
                );
                send.send(report).unwrap();
            });
            let report = receive
                .recv_timeout(Duration::from_secs(10))
                .expect("supervisor did not finish");
            worker.join().unwrap();
            server_stop.store(true, Ordering::Release);
            server.join().unwrap();
            report
        });
        drop(directory);
        (report, trace.into_inner().unwrap(), health.snapshot())
    }

    fn ok(result: Value) -> Option<Value> {
        Some(json!({"result":result}))
    }
    fn opened(lease: &str) -> Option<Value> {
        ok(json!({"type":"view_opened","lease":lease,"epoch":lease,"revision":0,"ttl_ms":5000}))
    }
    fn replaced(request: &Value) -> Option<Value> {
        ok(
            json!({"type":"view_replaced","epoch":request["params"]["epoch"],"revision":request["params"]["revision"]}),
        )
    }

    fn name_hint(context: &Controls<'_>) {
        let endpoint = socket::select(context.path).unwrap();
        context.shared.lock().unwrap()["_publisher_names"] = json!([{
            "id":format!("observation:{}", "b".repeat(64)), "revision":"association",
            "until":naming_tick(Instant::now() + Duration::from_secs(30)),
            "target":{"socket":endpoint.resolved,"device":endpoint.device,"inode":endpoint.inode,
                "terminal_id":"terminal","runtime_generation":"generation"}}]);
    }

    fn naming_descriptor() -> Value {
        let mut result = descriptor(Value::Null);
        result["snapshot"]["terminal_navigation"] = json!({"version":1});
        result["snapshot"]["panes"] = json!([{"terminal_id":"terminal","pane_id":"pane",
            "tab_id":"tab","workspace_id":"workspace"}]);
        result
    }

    fn inspected() -> Value {
        json!({"type":"terminal_inspected","availability":"live","terminal_id":"terminal",
            "runtime_generation":"generation","pane_id":"pane","tab_id":"tab","workspace_id":"workspace"})
    }

    #[test]
    fn shutdown_retains_uncertain_and_permanent_close_failures_without_retry() {
        for mode in ["eof", "timeout", "rejection", "schema"] {
            let (report, trace, health) = fixture_controlled(
                move |request, context| match request["method"].as_str().unwrap() {
                    "session.snapshot" => ok(descriptor(Value::Null)),
                    "integration.view.open" => {
                        assert_eq!(context.health.snapshot()["state"], "starting");
                        opened("fresh")
                    }
                    "integration.view.replace" => {
                        assert_eq!(context.health.snapshot()["state"], "starting");
                        replaced(request)
                    }
                    "integration.view.close" => match mode {
                        "eof" => None,
                        "timeout" => {
                            thread::sleep(Duration::from_millis(300));
                            ok(json!({"type":"view_closed"}))
                        }
                        "rejection" => {
                            Some(json!({"error":{"code":"private_rejection","message":"private"}}))
                        }
                        "schema" => ok(json!({"type":"wrong"})),
                        _ => unreachable!(),
                    },
                    other => panic!("unexpected shutdown RPC: {other}"),
                },
                |context| {
                    if context.health.snapshot()["state"] == "publishing" {
                        context.stop.0.store(true, Ordering::Release);
                    }
                },
            );
            let code = match mode {
                "eof" => "incomplete_response",
                "timeout" => "timeout",
                "rejection" => "view_rejected",
                _ => "integration_view_schema_error",
            };
            assert_eq!(report["outcome"], "stopped", "{mode}: {report}");
            assert_eq!(report["diagnostics"], json!([code]), "{mode}: {report}");
            assert_eq!(health["state"], "stopped");
            assert_eq!(
                health["last_error"],
                if mode == "rejection" {
                    "presentation_failed"
                } else {
                    code
                }
            );
            assert_eq!(health["attempts"], 1);
            assert_eq!(
                trace
                    .iter()
                    .filter(|r| r["method"] == "integration.view.close")
                    .count(),
                1
            );
            assert_eq!(
                report["cleanup"],
                if mode == "rejection" {
                    "ttl_only"
                } else {
                    "ttl_only_uncertain"
                }
            );
        }
    }

    #[test]
    fn naming_inspect_invalid_envelopes_are_terminal_and_optional_metadata_is_benign() {
        for mode in [
            "wrong_id",
            "schema",
            "depth",
            "rejection",
            "extra",
            "optional",
            "navigation_absent",
            "unavailable",
            "interrupted",
            "schema_close_uncertain",
        ] {
            let (report, trace, health) = fixture_controlled(
                move |request, context| {
                    match request["method"].as_str().unwrap() {
                        "session.snapshot" if mode == "navigation_absent" => {
                            ok(descriptor(Value::Null))
                        }
                        "session.snapshot" => ok(naming_descriptor()),
                        "integration.view.open" => {
                            name_hint(context);
                            opened("fresh")
                        }
                        "terminal.inspect" => {
                            assert_eq!(context.health.snapshot()["state"], "starting");
                            match mode {
                                "wrong_id" => Some(json!({"id":"wrong","result":inspected()})),
                                "schema" | "schema_close_uncertain" => {
                                    ok(json!({"type":"terminal_inspected","availability":false}))
                                }
                                "depth" => {
                                    let mut value = json!(null);
                                    for _ in 0..34 {
                                        value = json!([value]);
                                    }
                                    Some(json!({"result":inspected(),"extra":value}))
                                }
                                "rejection" => {
                                    Some(json!({"error":{"code":"private","message":"private"}}))
                                }
                                "extra" => Some(json!({"result":inspected(),"extra":false})),
                                "unavailable" => ok(
                                    json!({"type":"terminal_inspected","availability":"unavailable",
                                "terminal_id":"terminal","runtime_generation":null,"pane_id":null,"tab_id":null,"workspace_id":null}),
                                ),
                                "interrupted" => {
                                    context.stop.0.store(true, Ordering::Release);
                                    ok(inspected())
                                }
                                _ => ok(inspected()),
                            }
                        }
                        "integration.view.replace" => {
                            // The valid snapshot intentionally lacks tabs/workspace
                            // metadata and its pane has no display label.
                            assert_eq!(request["params"]["items"][0]["label"], "Codex");
                            assert_eq!(context.health.snapshot()["state"], "starting");
                            replaced(request)
                        }
                        "integration.view.close"
                            if matches!(mode, "schema_close_uncertain" | "interrupted") =>
                        {
                            None
                        }
                        "integration.view.close" => ok(json!({"type":"view_closed"})),
                        other => panic!("{mode}: {other}"),
                    }
                },
                |context| {
                    if context.health.snapshot()["state"] == "publishing" {
                        context.stop.0.store(true, Ordering::Release);
                    }
                },
            );
            assert_eq!(health["attempts"], 1, "{mode}: {report}");
            if matches!(mode, "optional" | "navigation_absent" | "unavailable") {
                assert_eq!(health["state"], "stopped");
                assert_eq!(report["diagnostics"], json!([]));
                assert!(
                    trace
                        .iter()
                        .any(|r| r["method"] == "integration.view.replace")
                );
            } else {
                let code = match mode {
                    "rejection" => "view_rejected",
                    "interrupted" => "incomplete_response",
                    _ => "integration_view_schema_error",
                };
                assert_eq!(report["diagnostics"], json!([code]), "{mode}: {report}");
                assert_eq!(
                    health["state"],
                    if mode == "interrupted" {
                        "stopped"
                    } else {
                        "failed"
                    }
                );
                assert_eq!(
                    health["last_error"],
                    if mode == "rejection" {
                        "presentation_failed"
                    } else {
                        code
                    }
                );
                assert!(
                    !trace
                        .iter()
                        .any(|r| r["method"] == "integration.view.replace")
                );
            }
        }
    }

    #[test]
    fn accepted_poll_timeout_discards_old_selection_and_publishes_latest_on_fresh_lease() {
        let mut opens = 0;
        let mut polls = 0;
        let mut saw_reconnecting = false;
        let (report, trace, health) = fixture_controlled(
            move |request, context| {
                match request["method"].as_str().unwrap() {
                    "session.snapshot" => ok(descriptor(Value::Null)),
                    "integration.view.open" => {
                        opens += 1;
                        assert_eq!(
                            context.health.snapshot()["state"],
                            if opens == 1 {
                                "starting"
                            } else {
                                "reconnecting"
                            }
                        );
                        opened(if opens == 1 { "old" } else { "fresh" })
                    }
                    "integration.view.replace" => {
                        if opens == 2 {
                            assert_eq!(context.health.snapshot()["state"], "reconnecting");
                            assert_eq!(request["params"]["revision"], 1);
                            assert_eq!(request["params"]["items"][0]["label"], "Claude");
                            assert!(
                                !request["params"]["items"][0]["detail"]
                                    .as_str()
                                    .unwrap()
                                    .contains("selected")
                            );
                        }
                        replaced(request)
                    }
                    "integration.view.poll" => {
                        polls += 1;
                        let id = format!("observation:{}", "b".repeat(64));
                        if polls == 1 {
                            return ok(
                                json!({"type":"view_intents","epoch":"old","revision":1,"ttl_ms":5000,
                            "intents":[{"epoch":"old","revision":1,"item_id":id}]}),
                            );
                        }
                        assert_eq!(polls, 2);
                        context.shared.lock().unwrap()["observations"] = json!([{
                        "observation_id":"b".repeat(64),"provider":"claude","origin":"v1_receipt",
                        "capability":"activity","reported_state":"idle","freshness":"fresh","age_ms":0}]);
                        // Keep the accepted connection alive beyond the real 3s IO
                        // deadline, then send a late selection on the abandoned owner.
                        thread::sleep(Duration::from_millis(3100));
                        let end = Instant::now() + Duration::from_secs(2);
                        while context.health.snapshot()["last_error"] != "timeout"
                            && Instant::now() < end
                        {
                            thread::sleep(Duration::from_millis(1));
                        }
                        assert_eq!(context.health.snapshot()["state"], "reconnecting");
                        assert_eq!(context.health.snapshot()["last_error"], "timeout");
                        ok(
                            json!({"type":"view_intents","epoch":"old","revision":2,"ttl_ms":5000,
                        "intents":[{"epoch":"old","revision":2,"item_id":id}]}),
                        )
                    }
                    "integration.view.close" => ok(json!({"type":"view_closed"})),
                    other => panic!("{other}"),
                }
            },
            move |context| {
                let health = context.health.snapshot();
                if health["state"] == "reconnecting" {
                    saw_reconnecting = true;
                }
                if health["state"] == "publishing" && health["recoveries"] == 1 {
                    assert!(saw_reconnecting);
                    context.stop.0.store(true, Ordering::Release);
                }
            },
        );
        assert_eq!(health["recoveries"], 1, "{report}");
        assert_eq!(health["attempts"], 2);
        assert_eq!(report["diagnostics"], json!(["timeout"]));
        let frames: Vec<_> = trace
            .iter()
            .filter(|r| r["method"] == "integration.view.replace")
            .collect();
        assert_eq!(frames.len(), 3);
        assert!(
            frames[1]["params"]["items"][0]["detail"]
                .as_str()
                .unwrap()
                .contains("selected")
        );
        assert_eq!(frames[2]["params"]["lease"], "fresh");
        assert_eq!(frames[2]["params"]["revision"], 1);
        assert!(
            frames[2]["params"]["items"][0]["detail"]
                .as_str()
                .unwrap()
                .contains("IDLE")
        );
        let ids: std::collections::BTreeSet<_> =
            trace.iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(
            ids.len(),
            trace.len(),
            "timed-out requests must not be replayed"
        );
        assert_eq!(
            trace
                .iter()
                .filter(|r| r["method"] == "integration.view.poll")
                .count(),
            2
        );
        assert!(
            !trace
                .iter()
                .any(|r| r["method"] == "integration.view.close" && r["params"]["lease"] == "old")
        );
    }

    #[test]
    fn endpoint_replacement_during_backoff_is_terminal_without_replacement_rpc() {
        let replacement = Mutex::new(None::<UnixListener>);
        let (report, trace, health) = fixture_controlled(
            |request, _| {
                assert_eq!(request["method"], "session.snapshot");
                ok(descriptor(json!("occupied")))
            },
            |context| {
                if context.health.snapshot()["state"] == "reconnecting"
                    && replacement.lock().unwrap().is_none()
                {
                    // Keep the original listener alive so inode reuse cannot make
                    // this replacement accidentally look like the pinned endpoint.
                    std::fs::remove_file(context.path).unwrap();
                    let listener = UnixListener::bind(context.path).unwrap();
                    listener.set_nonblocking(true).unwrap();
                    std::fs::set_permissions(context.path, std::fs::Permissions::from_mode(0o600))
                        .unwrap();
                    *replacement.lock().unwrap() = Some(listener);
                }
            },
        );
        assert_eq!(report["diagnostics"], json!(["endpoint_replaced"]));
        assert_eq!(health["state"], "failed");
        assert_eq!(health["attempts"], 2);
        assert_eq!(trace.len(), 1);
        assert_eq!(
            replacement
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .accept()
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn candidate_ceiling_cleanup_permanent_stops_but_uncertain_recovers_fresh() {
        for mode in ["permanent", "uncertain"] {
            let mut opens = 0;
            let (report, trace, health) = fixture_controlled(
                move |request, context| match request["method"].as_str().unwrap() {
                    "session.snapshot" => ok(descriptor(Value::Null)),
                    "integration.view.open" => {
                        opens += 1;
                        if opens == 1 {
                            context.naming.store(1, Ordering::Release);
                        }
                        opened(if opens == 1 { "starved" } else { "fresh" })
                    }
                    "integration.view.close" if opens == 1 => {
                        assert_eq!(context.health.snapshot()["state"], "starting");
                        context.naming.store(2, Ordering::Release);
                        if mode == "permanent" {
                            ok(json!({"type":"wrong"}))
                        } else {
                            None
                        }
                    }
                    "integration.view.replace" => {
                        assert_eq!(request["params"]["lease"], "fresh");
                        assert_eq!(request["params"]["revision"], 1);
                        assert_eq!(context.health.snapshot()["state"], "reconnecting");
                        assert_eq!(
                            context.health.snapshot()["last_error"],
                            "incomplete_response"
                        );
                        replaced(request)
                    }
                    "integration.view.close" => ok(json!({"type":"view_closed"})),
                    other => panic!("{other}"),
                },
                |context| {
                    if context.health.snapshot()["state"] == "publishing" {
                        context.stop.0.store(true, Ordering::Release);
                    }
                },
            );
            assert_eq!(
                report["diagnostics"],
                json!([if mode == "permanent" {
                    "integration_view_schema_error"
                } else {
                    "incomplete_response"
                }])
            );
            assert_eq!(health["attempts"], if mode == "permanent" { 1 } else { 2 });
            assert_eq!(
                health["state"],
                if mode == "permanent" {
                    "failed"
                } else {
                    "stopped"
                }
            );
            assert_eq!(
                health["recoveries"],
                if mode == "permanent" { 0 } else { 1 }
            );
            assert_eq!(
                trace
                    .iter()
                    .filter(|r| r["method"] == "integration.view.close"
                        && r["params"]["lease"] == "starved")
                    .count(),
                1
            );
        }
    }

    #[test]
    fn uncertain_poll_abandons_owner_and_republishes_latest_expired_projection() {
        let mut opens = 0;
        let mut snapshots = 0;
        let (report, trace, health) = fixture(move |request, shared, stop, _| {
            match request["method"].as_str().unwrap() {
                "session.snapshot" => {
                    snapshots += 1;
                    ok(descriptor(if snapshots == 2 {
                        json!("old")
                    } else {
                        Value::Null
                    }))
                }
                "integration.view.open" => {
                    opens += 1;
                    opened(if opens == 1 { "old" } else { "new" })
                }
                "integration.view.replace" => replaced(request),
                "integration.view.poll" if request["params"]["lease"] == "old" => {
                    let mut latest = shared.lock().unwrap();
                    latest["observations"] = json!([{"observation_id":"c".repeat(64),
                        "provider":"djinn","origin":"djinn_native_event","capability":"activity",
                        "reported_state":"working","freshness":"fresh","age_ms":0}]);
                    latest["_publisher_current"] = json!([{"id":format!("observation:{}", "c".repeat(64)),
                        "until":naming_tick(Instant::now())}]);
                    None // EOF without a response: ownership is now uncertain.
                }
                "integration.view.poll" => {
                    stop.0.store(true, Ordering::Release);
                    ok(
                        json!({"type":"view_intents","epoch":"new","revision":1,"ttl_ms":5000,"intents":[]}),
                    )
                }
                "integration.view.close" => ok(json!({"type":"view_closed"})),
                other => panic!("{other}"),
            }
        });
        assert_eq!(report["outcome"], "stopped", "{report}");
        assert_eq!(health["recoveries"], 1);
        assert_eq!(health["attempts"], 3); // Busy descriptor is a separate backoff attempt.
        let frames: Vec<_> = trace
            .iter()
            .filter(|r| r["method"] == "integration.view.replace")
            .collect();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["params"]["lease"], "old");
        assert_eq!(frames[1]["params"]["lease"], "new");
        assert_eq!(frames[1]["params"]["revision"], 1);
        assert_eq!(frames[1]["params"]["items"], json!([]));
        assert_eq!(
            trace
                .iter()
                .filter(|r| r["params"]["lease"] == "old")
                .count(),
            2
        );
        assert!(
            !trace
                .iter()
                .any(|r| r["method"] == "integration.view.close" && r["params"]["lease"] == "old")
        );
    }

    #[test]
    fn uncertain_open_then_busy_rejection_negotiates_a_fresh_lease_without_guessing() {
        let mut opens = 0;
        let (report, trace, health) = fixture(move |request, _, stop, _| {
            match request["method"].as_str().unwrap() {
                "session.snapshot" => ok(descriptor(Value::Null)),
                "integration.view.open" => {
                    opens += 1;
                    match opens {
                        1 => None,
                        2 => Some(
                            json!({"error":{"code":"integration_view_busy","message":"private"}}),
                        ),
                        _ => opened("fresh"),
                    }
                }
                "integration.view.replace" => replaced(request),
                "integration.view.poll" => {
                    stop.0.store(true, Ordering::Release);
                    ok(
                        json!({"type":"view_intents","epoch":"fresh","revision":1,"ttl_ms":5000,"intents":[]}),
                    )
                }
                "integration.view.close" => ok(json!({"type":"view_closed"})),
                other => panic!("{other}"),
            }
        });
        assert_eq!(report["outcome"], "stopped");
        assert_eq!(health["attempts"], 3);
        assert_eq!(health["recoveries"], 1);
        assert_eq!(
            trace
                .iter()
                .filter(|r| r["method"] == "integration.view.open")
                .count(),
            3
        );
        let request_ids: std::collections::BTreeSet<_> = trace
            .iter()
            .map(|request| request["id"].as_str().unwrap())
            .collect();
        assert_eq!(request_ids.len(), trace.len(), "no request ID is replayed");
        assert_eq!(
            trace
                .iter()
                .filter(|r| r["method"] == "integration.view.replace")
                .count(),
            1
        );
        for request in trace.iter().filter(|r| r["params"].get("lease").is_some()) {
            assert_eq!(request["params"]["lease"], "fresh");
        }
    }

    #[test]
    fn ownership_expiry_recovers_but_never_closes_the_expired_token() {
        let mut opens = 0;
        let (_, trace, health) = fixture(move |request, _, stop, _| {
            match request["method"].as_str().unwrap() {
                "session.snapshot" => ok(descriptor(Value::Null)),
                "integration.view.open" => {
                    opens += 1;
                    opened(if opens == 1 { "expired" } else { "fresh" })
                }
                "integration.view.replace" if opens == 1 => Some(
                    json!({"error":{"code":"integration_view_lease_invalid_or_expired","message":"expired"}}),
                ),
                "integration.view.replace" => replaced(request),
                "integration.view.poll" => {
                    stop.0.store(true, Ordering::Release);
                    ok(
                        json!({"type":"view_intents","epoch":"fresh","revision":1,"ttl_ms":5000,"intents":[]}),
                    )
                }
                "integration.view.close" => ok(json!({"type":"view_closed"})),
                other => panic!("{other}"),
            }
        });
        assert_eq!(health["attempts"], 2);
        assert_eq!(health["recoveries"], 1);
        assert!(
            !trace
                .iter()
                .any(|r| r["method"] == "integration.view.close"
                    && r["params"]["lease"] == "expired")
        );
    }

    #[test]
    fn permanent_descriptor_failures_stop_without_open_or_retry() {
        for mode in ["schema", "protocol", "unsafe", "replacement"] {
            let (report, trace, health) = fixture(move |_, _, _, path| {
                let mut value = descriptor(Value::Null);
                match mode {
                    "schema" => {
                        value["snapshot"]["integration_views"]["sources"][0]["epoch"] = json!(false)
                    }
                    "protocol" => value["snapshot"]["protocol"] = json!(17),
                    "unsafe" => {
                        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))
                            .unwrap()
                    }
                    "replacement" => {
                        std::fs::remove_file(path).unwrap();
                        let replacement = UnixListener::bind(path).unwrap();
                        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                            .unwrap();
                        drop(replacement);
                    }
                    _ => unreachable!(),
                }
                ok(value)
            });
            assert_eq!(health["state"], "failed", "{mode}: {report}");
            assert_eq!(health["attempts"], 1, "{mode}: {report}");
            assert_eq!(trace.len(), 1, "{mode}: {trace:?}");
        }
    }

    #[test]
    fn busy_source_never_opens_or_closes_a_guessed_owner() {
        let start = Instant::now();
        let mut snapshots = 0;
        let (report, trace, health) = fixture(move |request, _, stop, _| {
            assert_eq!(request["method"], "session.snapshot");
            snapshots += 1;
            if snapshots == 2 {
                stop.0.store(true, Ordering::Release);
            }
            ok(descriptor(json!("occupied")))
        });
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(report["outcome"], "stopped");
        assert_eq!(health["state"], "stopped");
        assert_eq!(trace.len(), 2);
        assert_eq!(health["attempts"], 2);
    }

    #[test]
    fn cancellation_interrupts_retry_sleep_promptly() {
        let root = tempfile::tempdir().unwrap();
        let stop = Stop(AtomicBool::new(false));
        let server_stop = AtomicBool::new(false);
        let health = health::PublisherHealth::default();
        thread::scope(|scope| {
            let _shutdown = Shutdown {
                stop: &stop,
                server: &server_stop,
            };
            let worker = scope.spawn(|| {
                worker_report(
                    &PresentationRequest {
                        socket: root.path().join("absent").to_str().unwrap().into(),
                        source: "agents".into(),
                    },
                    &Mutex::new(projection()),
                    &stop,
                    &AtomicU64::new(0),
                    &health,
                )
            });
            let end = Instant::now() + Duration::from_secs(2);
            while health.snapshot()["state"] != "reconnecting" && Instant::now() < end {
                thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(health.snapshot()["state"], "reconnecting");
            let stopped = Instant::now();
            stop.0.store(true, Ordering::Release);
            assert_eq!(worker.join().unwrap()["outcome"], "stopped");
            assert!(stopped.elapsed() < Duration::from_millis(200));
        });
    }

    #[test]
    fn connection_classification_is_opt_in_and_restored_after_unwind() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("absent");
        let select = || socket::select(missing.to_str().unwrap()).unwrap_err().code;
        assert_eq!(select(), "io_error");
        crate::platform::observation_socket::with_connection_classification(|| {
            assert_eq!(select(), "connection_unavailable");
        });
        assert_eq!(select(), "io_error");
        let _ = std::panic::catch_unwind(|| {
            crate::platform::observation_socket::with_connection_classification(|| {
                panic!("test scope unwind");
            });
        });
        assert_eq!(select(), "io_error");
    }
}
