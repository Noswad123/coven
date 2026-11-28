#[cfg(unix)]
#[path = "support/integration_authority_ledger.rs"]
mod historical;

#[test]
#[cfg(unix)]
fn python_ledger_authority_corruption_and_projection_parity() {
    historical::parent(
        "ledger",
        env!("CARGO_BIN_EXE_coven"),
        "python_ledger_authority_corruption_and_projection_parity",
    );
}
