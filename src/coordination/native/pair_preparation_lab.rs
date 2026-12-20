//! Test-only terminal Consume preparation. Neither an apply success nor a Host
//! backend. Scope/audit DTOs have no capability constructor or grant conversion.
use super::*;
use crate::coordination::native::controller::{ControllerSemanticContext, EffectBudget};
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(in crate::coordination::native) struct SourceScope {
    root: PathBuf,
    root_identity: crate::native_profile::FileIdentity,
    workspace: crate::native_delivery::wire::Workspace,
    authority: String,
}
impl SourceScope {
    fn capture(caller: &TrustedCoordinationCaller) -> Self {
        Self {
            root: caller.root.clone(),
            root_identity: caller.root_identity.clone(),
            workspace: caller.workspace.clone(),
            authority: caller.authority.clone(),
        }
    }
}

/// Selection is for a LAB handle only. It does not register this K scope as a
/// candidate backend and does not gate legacy K APIs; that is Stage B work.
pub(in crate::coordination::native) struct LabRoute<'b> {
    scope: SourceScope,
    request: ExactRef,
    revision: u64,
    budget: &'b EffectBudget,
    generation: u64,
    nonce: Rc<()>,
    used: Cell<bool>,
}
pub(super) struct RouteClaim {
    generation: u64,
    nonce: Rc<()>,
}
impl RouteClaim {
    pub(super) fn generation(&self) -> u64 {
        self.generation
    }
    pub(super) fn nonce(&self) -> Rc<()> {
        self.nonce.clone()
    }
}
pub(super) struct LabDestination<'a> {
    pub laboratory: &'a mut dyn ConsumeLaboratory,
    pub claim: RouteClaim,
}
#[derive(Clone, Copy)]
pub(in crate::coordination::native) enum UnsupportedLabRoute {
    Apply,
    Replay,
    Grant,
    Projection,
    LinkedHistory,
    Settlement,
    Reporting,
    RawArtifact,
    Restore,
}
impl<'b> LabRoute<'b> {
    pub(in crate::coordination::native) fn select(
        caller: &TrustedCoordinationCaller,
        request: &Request,
        budget: &'b EffectBudget,
        generation: u64,
    ) -> crate::Result<Self> {
        request.validate()?;
        budget.check()?;
        crate::error::require(generation > 0, "lab_generation")?;
        Ok(Self {
            scope: SourceScope::capture(caller),
            request: reference(Domain::Request, request)?,
            revision: request.expected_revision,
            budget,
            generation,
            nonce: Rc::new(()),
            used: Cell::new(false),
        })
    }
    pub(super) fn claim(
        &self,
        caller: &TrustedCoordinationCaller,
        request: &Request,
        budget: &EffectBudget,
    ) -> crate::Result<RouteClaim> {
        crate::error::require(!self.used.replace(true), "lab_route_spent")?;
        crate::error::require(
            std::ptr::eq(self.budget, budget)
                && self.scope == SourceScope::capture(caller)
                && self.request == reference(Domain::Request, request)?
                && self.revision == request.expected_revision,
            "lab_route_binding",
        )?;
        budget.check()?;
        Ok(RouteClaim {
            generation: self.generation,
            nonce: self.nonce.clone(),
        })
    }
    pub(in crate::coordination::native) fn deny_other_candidate_route(
        &self,
        _operation: UnsupportedLabRoute,
    ) -> crate::Result<()> {
        Err(crate::Error("lab_preparation_only"))
    }
    pub(in crate::coordination::native) fn generation(&self) -> u64 {
        self.generation
    }
}

#[derive(Debug, serde::Serialize)]
pub(in crate::coordination::native) struct PairAudit {
    pub source: SourceScope,
    pub request: ExactRef,
    pub predecessor: Option<ExactRef>,
    pub stage_revision: u64,
    pub confirm_revision: u64,
    pub stage_ref: ExactRef,
    pub confirm_ref: ExactRef,
    pub stage_bytes: Vec<u8>,
    pub confirm_bytes: Vec<u8>,
    pub lab_generation: u64,
}
#[derive(Debug)]
pub(in crate::coordination::native) struct LabRun {
    pub witness_syncs: usize,
    pub payload_syncs: usize,
    pub publication_syncs: usize,
    pub cleanup_syncs: usize,
}
#[derive(Debug)]
pub(in crate::coordination::native) struct LabObservation {
    pub audit: PairAudit,
    pub lab_result: crate::Result<LabRun>,
}
pub(in crate::coordination::native) trait ConsumeLaboratory {
    fn route(&self) -> &LabRoute<'_>;
    fn accept(&mut self, pair: PreparedNativePair<'_, '_>) -> crate::Result<LabRun>;
}
pub(in crate::coordination::native) struct ConsumePreparation<'a, 'clock> {
    pub request: &'a Request,
    pub authorization: SemanticAuthorization<'a>,
    pub context: &'a ControllerSemanticContext<'clock>,
    pub budget: &'a EffectBudget,
    pub laboratory: &'a mut dyn ConsumeLaboratory,
}

impl PreparedNativePair<'_, '_> {
    pub(in crate::coordination::native) fn check(&self) -> crate::Result<()> {
        self.budget.check()?;
        self.guard.validate_for(&self.caller.root)?;
        self.caller.binding(self.guard)?;
        self.context.check(self.budget)?;
        crate::error::require(
            encode(&confirmation(self.entry))? == self.confirm_bytes
                && encode(self.confirm)? == self.confirm_bytes
                && encode(&self.entry.stage)? == self.entry.stage_bytes,
            "lab_native_pair_changed",
        )?;
        self.budget.check()
    }
    pub(in crate::coordination::native) fn check_route(
        &self,
        route: &LabRoute<'_>,
        generation: u64,
        lab_directory: &Path,
    ) -> crate::Result<()> {
        crate::error::require(
            route.used.get()
                && Rc::ptr_eq(&self.nonce, &route.nonce)
                && std::ptr::eq(self.budget, route.budget)
                && self.generation == generation
                && route.generation == generation
                && route.scope == SourceScope::capture(self.caller)
                && self.entry.stage.request_ref == route.request
                && self.entry.stage.revision == route.revision + 1,
            "lab_view_binding",
        )?;
        self.check()?;
        let lab = lab_directory.canonicalize()?;
        crate::error::require(
            !lab.starts_with(&self.caller.root) && !self.caller.root.starts_with(&lab),
            "lab_directory_overlap",
        )?;
        self.budget.check()
    }
    pub(in crate::coordination::native) fn budget(&self) -> &EffectBudget {
        self.budget
    }
    pub(in crate::coordination::native) fn sizes(&self) -> (usize, usize) {
        (self.entry.stage_bytes.len(), self.confirm_bytes.len())
    }
    pub(in crate::coordination::native) fn audit(&self) -> PairAudit {
        PairAudit {
            source: SourceScope::capture(self.caller),
            request: self.entry.stage.request_ref.clone(),
            predecessor: self.entry.stage.previous_ref.clone(),
            stage_revision: self.entry.stage.revision,
            confirm_revision: self.confirm.revision,
            stage_ref: self.entry.stage_ref.clone(),
            confirm_ref: hash(Domain::Frame, self.confirm)
                .expect("already encoded native confirmation"),
            stage_bytes: self.entry.stage_bytes.clone(),
            confirm_bytes: self.confirm_bytes.to_vec(),
            lab_generation: self.generation,
        }
    }
}

impl NativeCoordination {
    /// Target preparation consumes the real semantic context but deliberately
    /// never calls completed()/mark_fresh(): postcheck cannot claim an apply.
    pub(in crate::coordination::native) fn controller_prepare_consume_lab(
        &mut self,
        input: ConsumePreparation<'_, '_>,
    ) -> NativeResult<LabObservation> {
        let ConsumePreparation {
            request,
            authorization,
            context,
            budget,
            laboratory,
        } = input;
        if !matches!(&request.control, Control::Consume(_))
            || !matches!(authorization, SemanticAuthorization::Consume(_))
        {
            return Err(Error::new(Reason::Unauthorized));
        }
        request
            .validate()
            .map_err(|_| Error::new(Reason::SchemaInvalid))?;
        let claim = laboratory
            .route()
            .claim(&self.caller, request, budget)
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        context
            .matches(request)
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        context
            .begin()
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        context
            .bind_grant(request, authorization, &self.caller)
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        context
            .check(budget)
            .map_err(|_| Error::new(Reason::ReviewBlocked))?;
        authorization
            .authorize(request, &self.caller)
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        context
            .check(budget)
            .map_err(|_| Error::new(Reason::ReviewBlocked))?;
        match self.apply_evidence_to(
            &encoded(request)?,
            None,
            Some(authorization),
            &storage::SystemEvidenceIo,
            Some(budget),
            ApplyRoute {
                current: Some(context),
                lab: Some(LabDestination { laboratory, claim }),
                candidate: None,
                imports: None,
            },
        )? {
            std::ops::ControlFlow::Break(observation) => Ok(observation),
            std::ops::ControlFlow::Continue(_) => Err(Error::new(Reason::Unauthorized)),
        }
    }
}
