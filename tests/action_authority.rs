#[cfg(unix)]
#[path = "support/integration_authority_action.rs"]
mod historical;

#[test]
#[cfg(unix)]
fn python_action_authority_inspection_and_refusal_parity() {
    historical::parent(
        "action",
        env!("CARGO_BIN_EXE_coven"),
        "python_action_authority_inspection_and_refusal_parity",
    );
}
