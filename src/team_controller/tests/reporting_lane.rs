//! Compiled inside J's controlled transport tests. Only actual J/N services issue proof.
use super::*;
use crate::handoff_reporting::native::{
    controller::ControllerReporting,
    journal::{Journal, KnownOwnership},
    service::{NativeReporting, ReportingCaller, ReportingHost},
};
use std::{
    cell::{Cell, OnceCell},
    rc::Rc,
};

struct Clock {
    wall: u64,
    origin: Instant,
    now: Rc<Cell<u64>>,
}
impl Clock {
    fn sample(&self) -> u64 {
        let now = self.wall + self.origin.elapsed().as_millis() as u64;
        self.now.set(now);
        now
    }
}
struct Owner {
    clock: Rc<Clock>,
    generation: String,
    stop: Arc<AtomicBool>,
    release: Rc<super::super::super::release::ReleaseAuthority>,
}
impl ReportingHost for Owner {
    fn now_unix_ms(&self) -> Result<u64> {
        Ok(self.clock.sample())
    }
    fn authorize(&self, _: &types::Request, _: bool) -> Result<()> {
        require(
            !self.stop.load(Ordering::Acquire),
            "native_reporting_cancelled",
        )
    }
    fn authorize_read(&self, _: Option<&ExactRef>) -> Result<()> {
        require(
            !self.stop.load(Ordering::Acquire),
            "native_reporting_cancelled",
        )
    }
    fn owner_generation(&self) -> Result<String> {
        Ok(self.generation.clone())
    }
    fn current(&self, g: &str) -> Result<()> {
        require(
            g == self.generation && !self.stop.load(Ordering::Acquire),
            "owner_unavailable",
        )
    }
    fn release_snapshot(&self, g: &str) -> Result<super::super::super::release::ReleaseSnapshot> {
        self.current(g)?;
        self.clock.sample();
        self.release.snapshot()
    }
}
struct Channel {
    clock: Rc<Clock>,
    stop: Arc<AtomicBool>,
    release: Rc<super::super::super::release::ReleaseAuthority>,
    consent: ConsentRecord,
    selections: Rc<[OnceCell<(Receive, ReadAuthority)>; 16]>,
    source: PathBuf,
}
impl ChannelHost for Channel {
    fn now_unix_ms(&self) -> Result<u64> {
        Ok(self.clock.sample())
    }
    fn current(&self, _: &ChannelSelection, _: u64) -> Result<()> {
        require(
            !self.stop.load(Ordering::Acquire),
            "native_reporting_cancelled",
        )
    }
    fn release_snapshot(&self) -> Result<super::super::super::release::ReleaseSnapshot> {
        self.clock.sample();
        self.release.snapshot()
    }
    fn consent(&self, _: &Receive) -> Result<&ConsentRecord> {
        Ok(&self.consent)
    }
    fn read_authority(&self, s: &Selector) -> Result<&ReadAuthority> {
        self.selections
            .iter()
            .filter_map(OnceCell::get)
            .find(|(_, r)| {
                r.delivery_key == s.delivery_key && r.binding_sha256 == s.expected_binding_sha256
            })
            .map(|(_, r)| r)
            .ok_or(crate::Error("controlled_read_unselected"))
    }
    fn authorize_receive(
        &self,
        _: &ChannelSelection,
        r: &Receive,
        _: &ConsentRecord,
        _: u64,
    ) -> Result<()> {
        require(
            self.selections
                .iter()
                .filter_map(OnceCell::get)
                .any(|(selected, _)| selected == r),
            "controlled_receive_unselected",
        )
    }
    fn authorize_read(
        &self,
        _: &ChannelSelection,
        s: &Selector,
        r: &ReadAuthority,
        _: u64,
    ) -> Result<()> {
        require(
            s.delivery_key == r.delivery_key && s.expected_binding_sha256 == r.binding_sha256,
            "controlled_read_unselected",
        )
    }
    fn approve_source(&self, s: &ChannelSelection) -> Result<()> {
        require(s.origin == Origin::Controlled, "source_unqualified")
    }
    fn delivery_source(&self, _: &ChannelSelection, s: &Selector) -> Result<DeliverySource> {
        require(
            s.delivery_key.len() == 64 && s.delivery_key.bytes().all(|b| b.is_ascii_hexdigit()),
            "controlled_source_key",
        )?;
        let value = n::parse_json(&crate::read_fs::read_regular(
            &self.source.join(&s.delivery_key),
            MIB,
        )?)?;
        Ok(DeliverySource {
            receipt: serde_json::from_value(value["receipt"].clone())?,
            status: serde_json::from_value(value["status"].clone())?,
            request_message: serde_json::from_value(value["message"].clone())?,
            summary_message: None,
            event_range: serde_json::from_value(value["receipt"]["event_range"].clone())?,
            events: std::array::from_fn(|i| DeliveryEvent {
                aggregate_id: value["events"][i]["aggregate_id"].as_str().unwrap().into(),
                sequence: value["events"][i]["sequence"].as_u64().unwrap(),
                payload: value["events"][i]["payload"].clone(),
            }),
        })
    }
}

pub(crate) struct ControlledLane {
    root: PathBuf,
    store: Option<(Journal, SelectedChannel)>,
    owner: tempfile::TempDir,
    _source: tempfile::TempDir,
    peer: Peer,
    clock: Rc<Clock>,
    generation: String,
    stop: Arc<AtomicBool>,
    release: Rc<super::super::super::release::ReleaseAuthority>,
    consent: ConsentRecord,
    template: Receive,
    selections: Rc<[OnceCell<(Receive, ReadAuthority)>; 16]>,
    sends: Arc<AtomicUsize>,
    drop_ack: Arc<AtomicBool>,
    sequence: usize,
    previous: Option<String>,
    pending: Option<(types::Request, Selector)>,
}
impl Drop for ControlledLane {
    fn drop(&mut self) {
        // Stop/reap the source writer before any owned source/catalog TempDir
        // fields are removed, including during a failed service operation.
        self.peer.stop.store(true, Ordering::Release);
        if let Some(thread) = self.peer.thread.take() {
            let joined = thread.join();
            if !std::thread::panicking() {
                joined.unwrap();
            }
        }
    }
}
impl ControlledLane {
    pub(crate) fn new(
        root: &Path,
        outside: &Path,
        workspace: Workspace,
        report: &n::wire::Report,
        clock: (u64, Instant, String),
        stop: Arc<AtomicBool>,
        deadline: Instant,
    ) -> Result<Self> {
        let budget = CallBudget::new(deadline, stop.clone())?;
        budget.check()?;
        let source = tempfile::Builder::new().prefix("ns").tempdir_in(outside)?;
        let writer = source.path().to_path_buf();
        let sends = Arc::new(AtomicUsize::new(0));
        let count = sends.clone();
        let drop_ack = Arc::new(AtomicBool::new(false));
        let lost = drop_ack.clone();
        let (wall, origin, generation) = clock;
        let peer = Peer::new_in(outside, move |request| {
            let result = receiver(
                request,
                &writer,
                &count,
                wall + origin.elapsed().as_millis() as u64,
            );
            if request.method == "handoff_receive" && lost.swap(false, Ordering::AcqRel) {
                vec![]
            } else {
                result
            }
        });
        budget.check()?;
        let selection = peer.selection();
        let mut template = prepared().receive;
        template.destination = selection.destination.clone();
        let hash = n_hash(n::DeliveryDomain::Destination, &template.destination)?;
        template.destination_ref = ExactRef {
            id: hash.clone(),
            sha256: hash,
        };
        template.sender.controller_authority_id = report.basis.rows[0].caller.authority_id.clone();
        template.sender.run_id = report.basis.rows[0].caller.run_id.clone();
        let mut consent: ConsentRecord = fixture("consent");
        consent.grant.sender = template.sender.clone();
        consent.grant.batch_ref = report.batch_ref.clone();
        consent.grant.authorized_batch_vector_ref =
            report.basis.authorized_batch_vector_ref.clone();
        consent.grant.destination_ref = template.destination_ref.clone();
        consent.grant.not_before_unix_ms = wall;
        consent.grant.expires_at_unix_ms = wall + 240000;
        template.consent_ref = n::reference(
            n::Domain::Delivery(n::DeliveryDomain::Consent),
            &serde_json::to_value(&consent)?,
            &consent.consent_id,
        )?;
        let clock = Rc::new(Clock {
            wall,
            origin,
            now: Rc::new(Cell::new(wall)),
        });
        clock.sample();
        let release = super::super::super::release::ReleaseAuthority::controlled(clock.now.clone());
        let selections = Rc::new(std::array::from_fn(|_| OnceCell::new()));
        let channel = SelectedChannel::provision(
            selection,
            Box::new(Channel {
                clock: clock.clone(),
                stop: stop.clone(),
                release: release.clone(),
                consent: consent.clone(),
                selections: selections.clone(),
                source: source.path().into(),
            }),
        )?;
        let owner = tempfile::Builder::new().prefix("jo").tempdir_in(outside)?;
        let guard = budget.guard(root)?;
        let ownership = KnownOwnership::controlled(
            &guard,
            owner.path().into(),
            &template.sender.controller_authority_id,
            workspace,
        )?;
        drop(guard);
        budget.check()?;
        Ok(Self {
            root: root.into(),
            store: Some((Journal::new(ownership), channel)),
            owner,
            _source: source,
            peer,
            clock,
            generation,
            stop,
            release,
            consent,
            template,
            selections,
            sends,
            drop_ack,
            sequence: 0,
            previous: None,
            pending: None,
        })
    }
    fn caller<'a>(
        &self,
        caller: &'a crate::coordination::native::TrustedCoordinationCaller,
        query: Vec<u8>,
        budget: &CallBudget,
    ) -> Result<ReportingCaller<'a>> {
        ReportingCaller::provision_with_budget(
            &self.root,
            caller,
            query,
            Box::new(Owner {
                clock: self.clock.clone(),
                generation: self.generation.clone(),
                stop: self.stop.clone(),
                release: self.release.clone(),
            }),
            Some(budget),
        )
    }
    fn stats(&self, budget: &CallBudget) -> Result<serde_json::Value> {
        let _guard = budget.guard(&self.root)?;
        let raw = crate::read_fs::read_regular(&self.owner.path().join("inventory"), 16 * MIB)?;
        let value = n::parse_json(&raw)?;
        let sum = |field: &str| {
            value[field]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["bytes"].as_u64().unwrap())
                .sum::<u64>()
        };
        Ok(
            serde_json::json!({"frames":value["leaves"].as_array().unwrap().len(),"bytes":sum("leaves"),"holds":sum("holds"),"reserved_bytes":sum("reservations"),"reservation_frames":value["reservations"].as_array().unwrap().iter().map(|r|r["frames"].as_u64().unwrap()).sum::<u64>(),"publication_reserve":value["publication_reserve"]}),
        )
    }
    fn head(&self, budget: &CallBudget) -> Result<u64> {
        Ok(self.stats(budget)?["frames"].as_u64().unwrap())
    }
    fn receive(&self, report: &n::wire::Report) -> Result<(Receive, Selector)> {
        require(
            report.batch_ref == self.consent.grant.batch_ref
                && report.basis.authorized_batch_vector_ref
                    == self.consent.grant.authorized_batch_vector_ref,
            "binding_mismatch",
        )?;
        let mut receive = self.template.clone();
        receive.report_ref = n::reference(
            n::Domain::Reporting(n::ReportingDomain::Report),
            &serde_json::to_value(report)?,
            &report.logical_summary_key,
        )?;
        receive.logical_summary_key = report.logical_summary_key.clone();
        receive.basis_sha256 = report.basis_sha256.clone();
        receive.report_utf8 = report.summary_utf8.clone();
        receive.report_bytes = receive.report_utf8.len() as u64;
        receive.report_sha256 = n::raw_sha256(receive.report_utf8.as_bytes());
        receive.batch_ref = report.batch_ref.clone();
        receive.authorized_batch_vector_ref = report.basis.authorized_batch_vector_ref.clone();
        receive.delivery_key = n_hash(
            n::DeliveryDomain::DeliveryKey,
            &DeliveryKey {
                logical_summary_key: receive.logical_summary_key.clone(),
                destination_ref: receive.destination_ref.clone(),
            },
        )?;
        let mut read: ReadAuthority = fixture("read_authority");
        read.sender = receive.sender.clone();
        read.delivery_key = receive.delivery_key.clone();
        read.binding_sha256 = n_hash(n::DeliveryDomain::Binding, &receive)?;
        read.not_before_unix_ms = self.clock.wall;
        read.expires_at_unix_ms = self.consent.grant.expires_at_unix_ms + 1;
        let selector = Selector {
            contract: n::DELIVERY.into(),
            receiver_id: read.receiver_id.clone(),
            delivery_key: read.delivery_key.clone(),
            expected_binding_sha256: read.binding_sha256.clone(),
            read_authorization_ref: n::reference(
                n::Domain::Delivery(n::DeliveryDomain::ReadAuthority),
                &serde_json::to_value(&read)?,
                &read.read_id,
            )?,
        };
        self.selections[self.sequence]
            .set((receive.clone(), read))
            .map_err(|_| crate::Error("controlled_selection_spent"))?;
        Ok((receive, selector))
    }
    pub(crate) fn deliver(
        &mut self,
        caller: &crate::coordination::native::TrustedCoordinationCaller,
        query: Vec<u8>,
        report: n::wire::Report,
        deadline: Instant,
    ) -> Result<serde_json::Value> {
        let budget = CallBudget::new(deadline, self.stop.clone())?;
        if self.previous.as_ref() == Some(&report.logical_summary_key) {
            return Ok(
                serde_json::json!({"delivery":"same-basis-no-retry","rows":report.basis.rows.len(),"basis":report.basis,"receives":self.sends.load(Ordering::Acquire)}),
            );
        }
        self.previous = Some(report.logical_summary_key.clone());
        require(self.sequence < 16, "controlled_lane_limit")?;
        let before = self.stats(&budget)?;
        let (receive, selector) = self.receive(&report)?;
        let reporting_caller = self.caller(caller, query, &budget)?;
        let service =
            NativeReporting::from_controlled_store(self.store.take().unwrap(), reporting_caller);
        let port = ControllerReporting::provision(service);
        let index = self.sequence;
        self.sequence += 1;
        let result = (|| {
            let prepare = types::Request {
                contract: CONTRACT.into(),
                authority_id: receive.sender.controller_authority_id.clone(),
                request_id: format!("lane-prepare-{index}"),
                expected_revision: before["frames"].as_u64().unwrap(),
                at_unix_ms: self.clock.sample(),
                operation: Operation::Prepare(Box::new(Prepare {
                    report: report.clone(),
                    receive,
                })),
            };
            let prepared = port.prepare(&prepare, deadline, self.stop.clone())?;
            require(
                prepared.durability == Durability::Committed
                    && prepared.receipt.outcome == Outcome::Recorded,
                "storage_uncertain",
            )?;
            let lookup = port.lookup(&prepare.request_id, deadline, self.stop.clone())?;
            let intent = lookup
                .intent
                .ok_or(crate::Error("native_reporting_unknown"))?
                .reference()?;
            let claim = types::Request {
                request_id: format!("lane-claim-{index}"),
                expected_revision: self.head(&budget)?,
                at_unix_ms: self.clock.sample(),
                operation: Operation::Claim(IntentSelector {
                    intent_ref: intent.clone(),
                }),
                ..prepare
            };
            self.pending = Some((claim.clone(), selector.clone()));
            let (_, reply) = port.claim_and_dispatch(
                &claim,
                correlation(index, 0),
                &selector,
                deadline,
                self.stop.clone(),
            )?;
            require(reply.is_some(), "native_reporting_unknown")?;
            require(
                port.status(&intent, deadline, self.stop.clone())?
                    .intent
                    .state
                    == State::Received,
                "native_reporting_unknown",
            )?;
            let request = types::Request {
                request_id: format!("lane-reconcile-{index}"),
                expected_revision: self.head(&budget)?,
                at_unix_ms: self.clock.sample(),
                operation: Operation::Reconcile(IntentSelector {
                    intent_ref: intent.clone(),
                }),
                ..claim.clone()
            };
            let record = types::Request {
                request_id: format!("lane-read-outcome-{index}"),
                expected_revision: request.expected_revision + 2,
                operation: Operation::Record(RecordOutcome {
                    intent_ref: intent,
                    evidence_ref: None,
                    state: RecordState::Unknown,
                }),
                ..request.clone()
            };
            let reconciled = port
                .reconcile(
                    &request,
                    record,
                    &selector,
                    [correlation(index, 1), correlation(index, 2)],
                    deadline,
                    self.stop.clone(),
                )?
                .ok_or(crate::Error("native_reporting_unknown"))?;
            require(
                reconciled.durability == Durability::Committed
                    && reconciled.receipt.outcome == Outcome::Recorded,
                "storage_uncertain",
            )?;
            let replay = port.claim_and_dispatch(
                &claim,
                correlation(index, 3),
                &selector,
                deadline,
                self.stop.clone(),
            )?;
            require(replay.1.is_none(), "controlled_duplicate_dispatch")?;
            self.pending = None;
            Ok(())
        })();
        self.store = Some(port.into_controlled_store());
        let after = self.stats(&budget);
        Ok(
            serde_json::json!({"delivery":if result.is_ok(){"received"}else{"refused"},"error":result.err().map(|e:crate::Error|e.code()),"rows":report.basis.rows.len(),"verification_refs":report.basis.rows.iter().map(|row|row.verification_refs.len()).sum::<usize>(),"human_refs":report.basis.rows.iter().map(|row|row.human_decision_refs.len()).sum::<usize>(),"basis":report.basis,"before":before,"after":after.ok(),"receives":self.sends.load(Ordering::Acquire)}),
        )
    }
    pub(crate) fn receives(&self) -> usize {
        self.sends.load(Ordering::Acquire)
    }
    fn reconcile_pending(
        &mut self,
        caller: &crate::coordination::native::TrustedCoordinationCaller,
        query: Vec<u8>,
        deadline: Instant,
    ) -> Result<()> {
        let budget = CallBudget::new(deadline, self.stop.clone())?;
        let (claim, selector) = self
            .pending
            .clone()
            .ok_or(crate::Error("controlled_no_pending"))?;
        let reporting = self.caller(caller, query, &budget)?;
        let port = ControllerReporting::provision(NativeReporting::from_controlled_store(
            self.store.take().unwrap(),
            reporting,
        ));
        let result = (|| {
            let before = self.head(&budget)?;
            let replay = port.claim_and_dispatch(
                &claim,
                correlation(15, 0),
                &selector,
                deadline,
                self.stop.clone(),
            )?;
            require(replay.1.is_none(), "controlled_duplicate_dispatch")?;
            let Operation::Claim(selected) = claim.operation.clone() else {
                return Err(crate::Error("schema_invalid"));
            };
            let request = types::Request {
                request_id: "explicit-original-read-recovery".into(),
                expected_revision: before,
                at_unix_ms: self.clock.sample(),
                operation: Operation::Reconcile(selected.clone()),
                ..claim
            };
            let record = types::Request {
                request_id: "explicit-read-outcome".into(),
                expected_revision: before + 2,
                operation: Operation::Record(RecordOutcome {
                    intent_ref: selected.intent_ref.clone(),
                    evidence_ref: None,
                    state: RecordState::Unknown,
                }),
                ..request.clone()
            };
            port.reconcile(
                &request,
                record,
                &selector,
                [correlation(15, 1), correlation(15, 2)],
                deadline,
                self.stop.clone(),
            )?
            .ok_or(crate::Error("native_reporting_unknown"))?;
            require(
                self.head(&budget)? == before + 2,
                "controlled_two_reconcile_decisions",
            )?;
            self.pending = None;
            Ok(())
        })();
        self.store = Some(port.into_controlled_store());
        result
    }
}
fn correlation(index: usize, part: usize) -> String {
    format!("00000000-0000-4000-8000-{:012}", index * 4 + part + 1)
}

fn receiver(request: &n::wire::Request, root: &Path, count: &AtomicUsize, now: u64) -> Vec<u8> {
    let mut reply = n::wire::Reply {
        version: 1,
        id: Some(request.id.clone()),
        runtime_id: prepared().receive.destination.runtime_id,
        result: None,
        error: None,
    };
    match &request.params {
        Parameters::Receive(receive) => {
            let index = count.fetch_add(1, Ordering::AcqRel);
            let mut message: NativeRequestMessage = fixture("request_message");
            message.info.id = format!("msg_{}", &receive.delivery_key[..24]);
            message.info.time.created = now;
            message.parts[0].id = format!("prt_{}", &receive.delivery_key[..24]);
            message.parts[0].message_id = message.info.id.clone();
            message.parts[0].text = receive.report_utf8.clone();
            let mut receipt: n::wire::Receipt = fixture("receipt");
            receipt.receipt_id = format!("10000000-0000-4000-8000-{:012}", index + 1);
            receipt.delivery_key = receive.delivery_key.clone();
            receipt.binding_sha256 = n_hash(n::DeliveryDomain::Binding, receive).unwrap();
            receipt.report_ref = receive.report_ref.clone();
            receipt.report_bytes = receive.report_bytes;
            receipt.report_sha256 = receive.report_sha256.clone();
            receipt.batch_ref = receive.batch_ref.clone();
            receipt.authorized_batch_vector_ref = receive.authorized_batch_vector_ref.clone();
            receipt.destination_ref = receive.destination_ref.clone();
            receipt.consent_ref = receive.consent_ref.clone();
            receipt.accepted_at_unix_ms = now;
            receipt.message.message_id = message.info.id.clone();
            receipt.message.part_ids = vec![message.parts[0].id.clone()];
            receipt.message.message_sha256 = n_hash(n::DeliveryDomain::Message, &message).unwrap();
            receipt.event_range.first_seq = (2 * index + 1) as u64;
            receipt.event_range.last_seq = (2 * index + 2) as u64;
            n::check_receipt_inputs(receive, &receipt, &message).unwrap();
            let reference = n::reference(
                n::Domain::Delivery(n::DeliveryDomain::Receipt),
                &serde_json::to_value(&receipt).unwrap(),
                &receipt.receipt_id,
            )
            .unwrap();
            let status = n::wire::Status {
                contract: n::DELIVERY.into(),
                receiver_id: receipt.receiver_id.clone(),
                delivery_key: receipt.delivery_key.clone(),
                binding_sha256: receipt.binding_sha256.clone(),
                revision: 1,
                receipt_ref: reference.clone(),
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
            status.validate().unwrap();
            let value = serde_json::json!({"receipt":receipt,"status":status,"message":message,"events":[{"aggregate_id":receipt.event_range.aggregate_id,"sequence":receipt.event_range.first_seq,"payload":message.info},{"aggregate_id":receipt.event_range.aggregate_id,"sequence":receipt.event_range.last_seq,"payload":message.parts[0]}]});
            let path = root.join(&receive.delivery_key);
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .unwrap();
            file.write_all(&encode(&value).unwrap()).unwrap();
            file.sync_all().unwrap();
            crate::platform::sync_directory(root).unwrap();
            reply.result = Some(Box::new(Success::Received {
                receipt_ref: reference,
                receipt: Box::new(receipt),
                status: Box::new(status),
            }));
        }
        Parameters::Selector(selector) => {
            let value = n::parse_json(
                &crate::read_fs::read_regular(&root.join(&selector.delivery_key), MIB).unwrap(),
            )
            .unwrap();
            if request.method == "handoff_lookup" {
                let receipt: n::wire::Receipt =
                    serde_json::from_value(value["receipt"].clone()).unwrap();
                let reference = n::reference(
                    n::Domain::Delivery(n::DeliveryDomain::Receipt),
                    &serde_json::to_value(&receipt).unwrap(),
                    &receipt.receipt_id,
                )
                .unwrap();
                reply.result = Some(Box::new(Success::Lookup {
                    outcome: "found".into(),
                    receipt_ref: Some(reference),
                    receipt: Some(Box::new(receipt)),
                }));
            } else {
                reply.result = Some(Box::new(Success::Status {
                    outcome: "found".into(),
                    status: Some(Box::new(
                        serde_json::from_value(value["status"].clone()).unwrap(),
                    )),
                }));
            }
        }
    }
    n::encode_frame(&reply).unwrap()
}

#[test]
fn actual_lane_store_refresh_rejects_old_permit_before_receive() {
    crate::coordination::native::with_reporting_fixture(|root, caller, query, workspace| {
        let guard = crate::storage::WorkspaceGuard::existing(root, Duration::ZERO).unwrap();
        let report = derive_report(root, &query, caller, &guard).unwrap();
        drop(guard);
        let outside = tempfile::tempdir().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut lane = ControlledLane::new(
            root,
            outside.path(),
            workspace,
            &report,
            (10, Instant::now(), "original-owned-generation".into()),
            stopped.clone(),
            deadline,
        )
        .unwrap();
        let budget = CallBudget::new(deadline, stopped.clone()).unwrap();
        let (receive, selector) = lane.receive(&report).unwrap();
        let first = lane.caller(caller, query.clone(), &budget).unwrap();
        let service = NativeReporting::from_controlled_store(lane.store.take().unwrap(), first);
        let request = types::Request {
            contract: CONTRACT.into(),
            authority_id: "authority".into(),
            request_id: "old-permit-prepare".into(),
            expected_revision: 0,
            at_unix_ms: lane.clock.sample(),
            operation: Operation::Prepare(Box::new(Prepare { report, receive })),
        };
        service
            .prepare_with_budget(&request, Some(&budget))
            .unwrap();
        let intent = service
            .lookup_with_budget(&request.request_id, Some(&budget))
            .unwrap()
            .intent
            .unwrap()
            .reference()
            .unwrap();
        let claim = types::Request {
            request_id: "old-permit-claim".into(),
            expected_revision: 2,
            operation: Operation::Claim(IntentSelector { intent_ref: intent }),
            ..request
        };
        let (_, permit) = service.claim_with_budget(&claim, Some(&budget)).unwrap();
        let permit = permit.unwrap();
        let store = service.into_controlled_store();
        let fresh = lane.caller(caller, query, &budget).unwrap();
        let service = NativeReporting::from_controlled_store(store, fresh);
        assert_eq!(
            service
                .dispatch(permit, correlation(0, 0), &selector, &budget)
                .unwrap_err()
                .code(),
            "owner_unavailable"
        );
        assert!(
            service
                .claim_with_budget(&claim, Some(&budget))
                .unwrap()
                .1
                .is_none()
        );
        assert_eq!(lane.receives(), 0);
        lane.store = Some(service.into_controlled_store());
    });
}

#[test]
fn actual_lane_lost_ack_refresh_read_recovery_has_one_decision_and_no_resend() {
    crate::coordination::native::with_reporting_fixture(|root, caller, query, workspace| {
        let guard = crate::storage::WorkspaceGuard::existing(root, Duration::ZERO).unwrap();
        let report = derive_report(root, &query, caller, &guard).unwrap();
        drop(guard);
        let outside = tempfile::tempdir().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let mut lane = ControlledLane::new(
            root,
            outside.path(),
            workspace,
            &report,
            (10, Instant::now(), "original-owned-generation".into()),
            stopped,
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        lane.drop_ack.store(true, Ordering::Release);
        let result = lane
            .deliver(
                caller,
                query.clone(),
                report,
                Instant::now() + Duration::from_secs(2),
            )
            .unwrap();
        assert_eq!(result["delivery"], "refused");
        assert_eq!(lane.receives(), 1);
        assert!(lane.pending.is_some());
        lane.reconcile_pending(caller, query, Instant::now() + Duration::from_secs(5))
            .unwrap();
        assert_eq!(lane.receives(), 1);
        assert!(lane.pending.is_none());
    });
}
