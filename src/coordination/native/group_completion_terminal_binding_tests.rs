//! Parent/Owner selection only, not Host publication or terminal completion proof.
use super::*;

fn with_terminal_target(
    check: impl FnOnce(&mut gt::Parent, &gt::NormalAdmission, &Arc<gt::Target>),
) {
    let Prepared {
        root,
        inventory,
        seed,
        mut plan,
        ..
    } = Case::prepare(None);
    plan.roles[2].keys.reserve = "reserve-c".into();
    let (mut parent, admission) =
        gt::Parent::prepare_terminal(root.path(), inventory.path(), plan.clone()).unwrap();
    let state = group::Factory::construct(
        Seed {
            original: seed,
            plan,
            rejected: false,
            fault: group::Fault::None,
            terminal: false,
        },
        &parent.setup,
        Arc::new(group::Probe::default()),
    )
    .unwrap();
    parent.authorize_admission(&admission).unwrap();
    let clock = group::ClockOwner::new();
    let (target, selection) = parent.start(clock.pin()).unwrap();
    admission.begin_reserve_import().unwrap();
    check(&mut parent, &admission, &target);
    parent.fence();
    drop(selection);
    drop(state);
}

#[test]
fn terminal_import_binding_requires_selected_group_and_actual_parent_target() {
    with_terminal_target(|parent, _, target| {
        let group = target.terminal_import_group().unwrap();
        target.require_import_group(&group).unwrap();
        assert!(
            target
                .require_import_group(&group::GroupKey::terminal_import())
                .is_err()
        );
        let foreign = parent.foreign_target_for_fault(target).unwrap();
        assert!(foreign.require_import_group(&group).is_err());
        let binding = authority_domain::GroupImportBinding::bind(
            group,
            target.clone(),
            target.plan.roles[2].caller.clone(),
        );
        assert!(binding.is_ok());
        assert!(parent.next_units(target).is_err());
        assert!(parent.authorize_continuation_transport(target).is_err());
        target.clock.scalar().store(9, Ordering::Release);
        assert!(target.terminal_import_group().is_err());
    });
}

#[test]
fn terminal_import_binding_is_revoked_by_real_live_owner_drop() {
    with_terminal_target(|parent, _, target| {
        let group = target.terminal_import_group().unwrap();
        target.require_import_group(&group).unwrap();
        parent.drop_owner();
        assert!(target.closed_gate());
        assert!(target.require_import_group(&group).is_err());
        assert!(target.terminal_import_group().is_err());
    });
}

#[test]
fn terminal_admission_cannot_enter_ordinary_actor_or_construct_a_continuation() {
    let Prepared {
        root,
        inventory,
        seed,
        mut plan,
        ..
    } = Case::prepare(None);
    plan.roles[2].keys.reserve = "reserve-c".into();
    let constructions = seed.constructions.clone();
    let (mut parent, admission) =
        gt::Parent::prepare_terminal(root.path(), inventory.path(), plan.clone()).unwrap();
    let result = group::run(
        Seed {
            original: seed,
            plan,
            rejected: false,
            fault: group::Fault::None,
            terminal: false,
        },
        &mut parent,
        admission,
        group::Fault::None,
    );
    assert!(
        result
            .err()
            .is_some_and(|e| e.code() == "group_terminal_host_route_required")
    );
    assert_eq!(constructions.load(Ordering::Acquire), 0);
    assert!(!root.path().join(store::path(1)).exists());
}
