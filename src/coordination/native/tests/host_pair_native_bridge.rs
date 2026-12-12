//! Preparation-only lab handle. Not a selectable K backend or shared K gate.
//! Audit bytes are DATA; only the store-issued borrowed view enters this bridge.
use super::*;
use crate::coordination::native::{
    self as native,
    store::{
        PreparedNativePair,
        pair_preparation_lab::{ConsumeLaboratory, LabRoute, LabRun},
    },
};

pub(in crate::coordination::native::tests::durable) struct LabHost {
    host: Host,
    payload_limit: usize,
    stop_after_stage_sync: bool,
}
pub(in crate::coordination::native::tests::durable) struct NativeLab<'b> {
    host: Host,
    route: LabRoute<'b>,
    payload_limit: usize,
    fault: Fault,
}

impl LabHost {
    pub(in crate::coordination::native::tests::durable) fn enroll(
        root: &Path,
        generation: u64,
    ) -> Result<Self> {
        // Stable resources only; no Consume/pair preparation is performed here.
        Ok(Self {
            host: Host::enroll(
                root,
                PrototypeSelection::LiveOnlyV1,
                generation,
                &Unit::new(),
            )?,
            payload_limit: PAYLOAD,
            stop_after_stage_sync: false,
        })
    }
    pub(in crate::coordination::native::tests::durable) fn with_payload_limit(
        mut self,
        limit: usize,
    ) -> Result<Self> {
        require(limit > 0 && limit <= PAYLOAD, "lab_selection_cap")?;
        self.payload_limit = limit;
        Ok(self)
    }
    pub(in crate::coordination::native::tests::durable) fn stop_after_stage_file_sync(
        mut self,
    ) -> Self {
        self.stop_after_stage_sync = true;
        self
    }
    pub(in crate::coordination::native::tests::durable) fn bind<'b>(
        self,
        route: LabRoute<'b>,
    ) -> NativeLab<'b> {
        NativeLab {
            host: self.host,
            route,
            payload_limit: self.payload_limit,
            fault: Fault::new(if self.stop_after_stage_sync {
                Injection::Stop(Step::StageFileSync)
            } else {
                Injection::None
            }),
        }
    }
}

struct OriginalChecks<'v, 'a, 'clock> {
    view: &'v PreparedNativePair<'a, 'clock>,
    marker: Rc<Cell<bool>>,
}
impl Checks for OriginalChecks<'_, '_, '_> {
    fn check(&self) -> Result<()> {
        self.view.check()
    }
    fn deadline(&self) -> Instant {
        self.view.budget().absolute_deadline()
    }
    fn marker(&self) -> &Rc<Cell<bool>> {
        &self.marker
    }
    fn request_stop(&self) {
        self.view.budget().stop_for_controlled_test();
    }
}

impl ConsumeLaboratory for NativeLab<'_> {
    fn route(&self) -> &LabRoute<'_> {
        &self.route
    }
    fn accept(&mut self, view: PreparedNativePair<'_, '_>) -> Result<LabRun> {
        view.check_route(&self.route, self.host.life.generation, &self.host.path)?;
        // Bounds are checked before copying into the kernel Pair, leasing its
        // model pool, or writing BEGIN. Native K LIMIT and lab PAYLOAD differ.
        let (stage_len, confirm_len) = view.sizes();
        require(
            stage_len <= self.payload_limit && confirm_len <= self.payload_limit,
            "lab_payload_unsupported",
        )?;
        let audit = view.audit();
        let stage: native::types::Frame = serde_json::from_slice(&audit.stage_bytes)?;
        let confirm: native::types::Frame = serde_json::from_slice(&audit.confirm_bytes)?;
        require(
            stage.phase == native::types::Phase::Stage
                && confirm.phase == native::types::Phase::Confirm
                && stage.revision == audit.stage_revision
                && confirm.revision == audit.confirm_revision
                && stage.previous_ref == audit.predecessor
                && stage.request_ref == audit.request
                && confirm.previous_ref.as_ref() == Some(&audit.stage_ref)
                && confirm.stage_ref.as_ref() == Some(&audit.stage_ref)
                && confirm.request_ref == audit.request
                && native::reference(native::Domain::Frame, &stage)? == audit.stage_ref
                && native::reference(native::Domain::Frame, &confirm)? == audit.confirm_ref,
            "lab_native_encoding",
        )?;
        let request = stage
            .request
            .as_ref()
            .ok_or(crate::Error("lab_native_encoding"))?;
        require(
            matches!(&request.control, native::types::Control::Consume(_)),
            "lab_consume_only",
        )?;
        let pair = Pair {
            key: request.request_id.clone(),
            generation: self.host.life.generation,
            predecessor: serde_json::to_string(&audit.predecessor)?,
            stage: audit.stage_bytes,
            confirm: audit.confirm_bytes,
        };
        pair.check()?;
        let checks = OriginalChecks {
            view: &view,
            marker: Rc::new(Cell::new(false)),
        };
        // Marker only associates this wrapper in RAM. Every eligibility/stop
        // check above and in the kernel delegates to the REAL original budget.
        let mut token = self.host.begin(pair, &checks, &self.fault)?;
        self.host.stage(&mut token, &checks, &self.fault)?;
        let ack = self.host.commit(token, &checks, &self.fault)?;
        self.host.accept_ack(ack, &checks)?;
        view.check()?;
        let counts = self.host.syncs.borrow();
        Ok(LabRun {
            witness_syncs: counts.witness,
            payload_syncs: counts.file,
            publication_syncs: counts.directory,
            cleanup_syncs: counts.cleanup,
        })
    }
}

impl NativeLab<'_> {
    pub(in crate::coordination::native::tests::durable) fn model_charge(&self) -> usize {
        self.host.pool.borrow().charged_once()
    }
    pub(in crate::coordination::native::tests::durable) fn original_stop_evidence(
        &self,
    ) -> Result<StageStopEvidence> {
        let cold = ColdHistory::read(&self.host.path)?;
        let counts = self.host.syncs.borrow();
        Ok(StageStopEvidence {
            reached: self.fault.reached.get(),
            edges: self
                .fault
                .seen
                .borrow()
                .iter()
                .map(|(s, e)| format!("{s:?}:{e:?}"))
                .collect(),
            ledger_kinds: cold.records.iter().map(|r| r.kind.clone()).collect(),
            cold_pool_hold: cold.pool_hold,
            charged_once: self.host.pool.borrow().charged_once(),
            syncs: (
                counts.witness,
                counts.file,
                counts.directory,
                counts.cleanup,
            ),
            stage_temp: bytes(&opened(&self.host.dir, "stage.tmp", false)?, PAYLOAD)?,
            confirm_absent: !self.host.path.join("confirm.tmp").exists()
                && !self.host.path.join("confirm.final").exists(),
        })
    }
    pub(in crate::coordination::native::tests::durable) fn state(
        &self,
    ) -> (&'static str, bool, u64) {
        let gate = match self.host.life.gate.get() {
            Gate::Fresh => "fresh",
            Gate::Busy => "busy",
            Gate::AckReady => "ack_ready",
            Gate::Spent => "spent",
            Gate::Unknown => "unknown",
        };
        (
            gate,
            self.host.pool.borrow().leased,
            self.host.ledger.borrow().metadata().unwrap().len(),
        )
    }
    pub(in crate::coordination::native::tests::durable) fn payloads(
        &self,
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        Ok((
            fs::read(self.host.path.join("stage.final"))?,
            fs::read(self.host.path.join("confirm.final"))?,
        ))
    }
    pub(in crate::coordination::native::tests::durable) fn cold_is_data_only(
        &self,
    ) -> Result<(usize, usize)> {
        let cold = ColdHistory::read(&self.host.path)?;
        Ok((cold.records.len(), cold.pool_hold))
    }
}

#[derive(Debug)]
pub(in crate::coordination::native::tests::durable) struct StageStopEvidence {
    pub reached: bool,
    pub edges: Vec<String>,
    pub ledger_kinds: Vec<String>,
    pub cold_pool_hold: usize,
    pub charged_once: usize,
    pub syncs: (usize, usize, usize, usize),
    pub stage_temp: Vec<u8>,
    pub confirm_absent: bool,
}
