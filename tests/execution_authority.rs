#[cfg(unix)]
#[path = "support/integration_execution_authority.rs"]
mod integration_execution_authority;

#[test]
#[cfg(unix)]
fn python_execution_authority_history_and_refusal_parity() {
    integration_execution_authority::run(
        "authority",
        "python_execution_authority_history_and_refusal_parity",
    );
}
