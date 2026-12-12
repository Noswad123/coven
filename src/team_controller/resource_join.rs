//! Original-child resource custody. No result-file/metric/PID-based proof.
use super::{host::ExecutionGate, types::*, *};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    time::Instant,
};
pub(super) const FINALIZATION_FD: i32 = 192;
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct FinalizationBinding {
    pub version: u8,
    pub domain: String,
    pub slot: usize,
    pub generation: u64,
    pub selection: ExactRef,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    version: u8,
    binding: FinalizationBinding,
    handle: ExactRef,
    owner: ExactRef,
    start: ExactRef,
    resources_joined: bool,
}
pub(crate) struct ReportLaneClosed {
    scope: ReportLaneScope,
}
pub(crate) struct ReportLaneScope {
    handle: ExactRef,
    owner: ExactRef,
    selection: ExactRef,
    generation: String,
    gate: ExecutionGate,
}
impl ReportLaneScope {
    pub(super) fn issued(owner: &super::effect::LiveOwner) -> Result<Self> {
        owner.claim_report_scope()?;
        Ok(Self {
            handle: reference(Domain::Handle, owner.handle())?,
            owner: owner.owner_reference()?,
            selection: owner.report_selection()?,
            generation: owner.handle().owner_generation.clone(),
            gate: owner.gate().clone(),
        })
    }
}
/// Owns the actual selected adapter thread from spawn to join. There is no
/// conversion from an arbitrary joined thread plus a caller-supplied generation.
pub(crate) struct OwnedReportThread {
    thread: std::thread::JoinHandle<()>,
    scope: Option<ReportLaneScope>,
}
impl OwnedReportThread {
    pub(crate) fn spawn(work: impl FnOnce() + Send + 'static) -> Self {
        Self {
            thread: std::thread::spawn(work),
            scope: None,
        }
    }
    pub(crate) fn bind(&mut self, scope: ReportLaneScope) -> Result<()> {
        require(self.scope.is_none(), "dispatcher_reporter_rebound")?;
        self.scope = Some(scope);
        Ok(())
    }
    pub(crate) fn matches_generation(&self, generation: &str) -> bool {
        self.scope
            .as_ref()
            .is_none_or(|scope| scope.generation == generation)
    }
    pub(crate) fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }
    pub(crate) fn join(self) -> Result<Option<ReportLaneClosed>> {
        self.thread
            .join()
            .map_err(|_| crate::Error("dispatcher_reporter_failed"))?;
        Ok(self.scope.map(|scope| ReportLaneClosed { scope }))
    }
}
/// Consumed exactly once after pool retirement and irrevocable gate closure.
pub(super) struct ResourceJoinProof {
    handle: ExactRef,
    owner: ExactRef,
    start: ExactRef,
}
pub(super) struct JoinBinding<'a> {
    pub gate: &'a ExecutionGate,
    pub handle: &'a Handle,
    pub owner: ExactRef,
    pub start: ExactRef,
    pub report_selection: ExactRef,
}
impl ResourceJoinProof {
    pub(super) fn terminal(
        mut workers: super::worker::WorkerPool,
        monitor: super::host::StopMonitor,
        reporter: ReportLaneClosed,
        binding: JoinBinding<'_>,
    ) -> Result<Self> {
        let JoinBinding {
            gate,
            handle,
            owner,
            start,
            report_selection,
        } = binding;
        require(gate.closed(), "dispatcher_gate_open")?;
        workers.consume_reaped()?;
        monitor.consume_joined(gate)?;
        require(
            gate.dispatch_quiescent()
                && reporter.scope.gate.same(gate)
                && reporter.scope.generation == handle.owner_generation
                && reporter.scope.handle == reference(Domain::Handle, handle)?
                && reporter.scope.owner == owner
                && reporter.scope.selection == report_selection,
            "dispatcher_resources_not_joined",
        )?;
        Ok(Self {
            handle: reference(Domain::Handle, handle)?,
            owner,
            start,
        })
    }
}
pub(super) struct FinalizationSender {
    stream: UnixStream,
    binding: FinalizationBinding,
}
impl FinalizationSender {
    pub(super) fn authenticated(
        stream: UnixStream,
        binding: FinalizationBinding,
        _context: &super::host::OwnedHostContext,
    ) -> Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self { stream, binding })
    }
    pub(super) fn send(mut self, proof: ResourceJoinProof, deadline: Instant) -> Result<()> {
        let bytes = encode(&Receipt {
            version: 1,
            binding: self.binding,
            handle: proof.handle,
            owner: proof.owner,
            start: proof.start,
            resources_joined: true,
        })?;
        require(bytes.len() <= 2048, "dispatcher_receipt_limit")?;
        let mut sent = 0;
        while sent < bytes.len() {
            require(Instant::now() < deadline, "dispatcher_join_deadline")?;
            match self.stream.write(&bytes[sent..]) {
                Ok(0) => return Err(crate::Error("dispatcher_finalization_closed")),
                Ok(n) => sent += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::yield_now(),
                Err(e) => return Err(e.into()),
            }
        }
        require(Instant::now() < deadline, "dispatcher_join_deadline")?;
        self.stream.shutdown(std::net::Shutdown::Write)?;
        Ok(())
    }
}
pub(super) struct FinalizationReceiver {
    stream: UnixStream,
    binding: FinalizationBinding,
    handle: ExactRef,
    start: ExactRef,
    owner: Option<ExactRef>,
    bytes: Vec<u8>,
    spent: bool,
}
pub(crate) struct ClosedOwnedScope {
    binding: FinalizationBinding,
    handle: ExactRef,
    owner: Option<ExactRef>,
    start: ExactRef,
    never_released: bool,
}
impl ClosedOwnedScope {
    #[cfg(test)]
    pub(super) fn controlled_evidence(&self) -> serde_json::Value {
        serde_json::json!({"binding":self.binding,"handle":self.handle,"owner":self.owner,"start":self.start,"never_released":self.never_released})
    }
    pub(super) fn matches(
        &self,
        domain: &str,
        slot: usize,
        generation: u64,
        selection: &ExactRef,
    ) -> bool {
        self.binding.domain == domain
            && self.binding.slot == slot
            && self.binding.generation == generation
            && &self.binding.selection == selection
    }
    pub(super) fn handle(&self) -> &ExactRef {
        &self.handle
    }
    pub(super) fn owner(&self) -> &Option<ExactRef> {
        &self.owner
    }
    pub(super) fn start(&self) -> &ExactRef {
        &self.start
    }
    pub(super) fn never_released(&self) -> bool {
        self.never_released
    }
}
impl FinalizationReceiver {
    pub(super) fn new(
        stream: UnixStream,
        binding: FinalizationBinding,
        handle: ExactRef,
        start: ExactRef,
    ) -> Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            binding,
            handle,
            start,
            owner: None,
            bytes: Vec::with_capacity(2048),
            spent: false,
        })
    }
    pub(super) fn owner(&mut self, owner: ExactRef) {
        self.owner = Some(owner);
    }
    pub(super) fn poll(
        &mut self,
        child: &super::host::OwnedChildFinalized,
    ) -> Result<Option<ClosedOwnedScope>> {
        require(!self.spent, "dispatcher_closed_scope_spent")?;
        if !child.latch_attempted() {
            self.spent = true;
            return Ok(Some(ClosedOwnedScope {
                binding: self.binding.clone(),
                handle: self.handle.clone(),
                owner: self.owner.clone(),
                start: self.start.clone(),
                never_released: true,
            }));
        }
        require(
            child.success(),
            "dispatcher_child_failed_before_finalization",
        )?;
        let mut buf = [0; 512];
        let mut eof = false;
        loop {
            match self.stream.read(&mut buf) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => {
                    require(self.bytes.len() + n <= 2048, "dispatcher_receipt_limit")?;
                    self.bytes.extend_from_slice(&buf[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
        if !eof {
            return Ok(None);
        }
        let receipt: Receipt = serde_json::from_value(n::parse_json(&self.bytes)?)?;
        require(
            encode(&receipt)? == self.bytes
                && receipt.version == 1
                && receipt.resources_joined
                && receipt.binding == self.binding
                && receipt.handle == self.handle
                && receipt.start == self.start
                && Some(&receipt.owner) == self.owner.as_ref(),
            "dispatcher_finalization_binding",
        )?;
        self.spent = true;
        Ok(Some(ClosedOwnedScope {
            binding: self.binding.clone(),
            handle: self.handle.clone(),
            owner: self.owner.clone(),
            start: self.start.clone(),
            never_released: false,
        }))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn rf(value: &str) -> ExactRef {
        let hash = n::raw_sha256(value.as_bytes());
        ExactRef {
            id: hash.clone(),
            sha256: hash,
        }
    }
    #[test]
    fn dispatcher_join_receipt_unit_rejects_partial_foreign_duplicate_failed_or_unreaped() {
        for fault in [
            "partial",
            "foreign",
            "domain",
            "slot",
            "generation",
            "selection",
            "handle",
            "start",
            "version",
            "duplicate",
            "failed",
            "unreaped",
            "missing",
        ] {
            let (parent, mut child) = UnixStream::pair().unwrap();
            let binding = FinalizationBinding {
                version: 1,
                domain: "domain".into(),
                slot: 0,
                generation: 1,
                selection: rf("selection"),
            };
            let mut receiver =
                FinalizationReceiver::new(parent, binding.clone(), rf("handle"), rf("start"))
                    .unwrap();
            receiver.owner(rf("owner"));
            // UNIT protocol data only. This is deliberately NOT counted as an
            // actual ResourceJoinProof or a real-team settlement integration.
            let mut receipt = Receipt {
                version: 1,
                binding,
                handle: rf("handle"),
                owner: rf(if fault == "foreign" { "other" } else { "owner" }),
                start: rf("start"),
                resources_joined: true,
            };
            match fault {
                "domain" => receipt.binding.domain = "foreign".into(),
                "slot" => receipt.binding.slot = 1,
                "generation" => receipt.binding.generation += 1,
                "selection" => receipt.binding.selection = rf("other"),
                "handle" => receipt.handle = rf("other"),
                "start" => receipt.start = rf("other"),
                "version" => receipt.version = 2,
                _ => {}
            }
            let bytes = encode(&receipt).unwrap();
            match fault {
                "missing" => {}
                "partial" => child.write_all(&bytes[..bytes.len() / 2]).unwrap(),
                "duplicate" => {
                    child.write_all(&bytes).unwrap();
                    child.write_all(&bytes).unwrap();
                }
                _ => child.write_all(&bytes).unwrap(),
            };
            drop(child);
            if fault == "unreaped" {
                // No OwnedChildFinalized exists; the production API cannot be
                // entered with an exit boolean or receipt data alone.
                assert!(!receiver.spent);
            } else {
                let token = super::super::host::OwnedChildFinalized::unit_protocol_only(
                    fault != "failed",
                    true,
                );
                let result = receiver.poll(&token);
                assert!(result.is_err(), "{fault}");
            }
        }
    }
    #[test]
    fn dispatcher_join_receipt_unit_is_single_use_and_exact_generation_bound() {
        let (parent, mut child) = UnixStream::pair().unwrap();
        let binding = FinalizationBinding {
            version: 1,
            domain: "domain".into(),
            slot: 0,
            generation: 1,
            selection: rf("selection"),
        };
        let mut receiver =
            FinalizationReceiver::new(parent, binding.clone(), rf("handle"), rf("start")).unwrap();
        receiver.owner(rf("owner"));
        // Protocol-only data, not a resource-join integration or settlement grant.
        child
            .write_all(
                &encode(&Receipt {
                    version: 1,
                    binding,
                    handle: rf("handle"),
                    owner: rf("owner"),
                    start: rf("start"),
                    resources_joined: true,
                })
                .unwrap(),
            )
            .unwrap();
        drop(child);
        let token = super::super::host::OwnedChildFinalized::unit_protocol_only(true, true);
        let closed = receiver.poll(&token).unwrap().unwrap();
        assert!(closed.matches("domain", 0, 1, &rf("selection")));
        assert!(!closed.matches("domain", 0, 2, &rf("selection")));
        assert!(!closed.matches("domain", 1, 1, &rf("selection")));
        assert!(!closed.matches("foreign", 0, 1, &rf("selection")));
        assert!(!closed.matches("domain", 0, 1, &rf("other")));
        assert_eq!(
            receiver.poll(&token).err().unwrap().code(),
            "dispatcher_closed_scope_spent"
        );
    }
}
