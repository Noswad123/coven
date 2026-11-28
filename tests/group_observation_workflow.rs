//! Full native CLI workflow against independently captured historical results.
#[cfg(unix)]
#[path = "support/integration_observation_group.rs"]
mod fixture;
#[cfg(unix)]
#[path = "support/group_socket_fixture.rs"]
mod peer;

#[test]
#[cfg(unix)]
#[ignore = "self-exec private inert socket peer; exercised by the workflow parent"]
fn integration_observation_group_peer() {
    peer::run();
}

#[test]
#[cfg(unix)]
#[ignore = "self-exec descendant-held-pipe guard; exercised by the workflow parent"]
fn integration_observation_group_pipe_probe() {
    fixture::pipe_probe();
}

#[test]
#[cfg(unix)]
fn native_group_observation_workflow() {
    fixture::run(std::path::Path::new(env!("CARGO_BIN_EXE_coven")));
}
