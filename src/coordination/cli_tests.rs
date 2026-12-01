use super::*;

#[test]
fn coordination_cli_closed_routes_and_explicit_operator_flags() {
    assert!(
        Cli::try_parse_from([
            "coven",
            "coordination",
            "apply",
            "--workspace",
            ".",
            "--request",
            "op.json"
        ])
        .is_err()
    );
    let cli = Cli::try_parse_from([
        "coven",
        "coordination",
        "apply",
        "--workspace",
        ".",
        "--request",
        "op.json",
        "--operator",
        "owner",
        "--trust-local-operator",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Command::Coordination {
            command: Coordination::Apply {
                trust_local_operator: true,
                ..
            }
        }
    ));
    for verb in ["progress", "lookup"] {
        let args: Vec<std::ffi::OsString> = [
            "coven",
            "coordination",
            verb,
            "--workspace",
            ".",
            "--request",
            "q.json",
        ]
        .into_iter()
        .map(std::ffi::OsString::from)
        .collect();
        let (command, args) = cli_operands::checkpoint_compat(&args);
        let matches = command.try_get_matches_from(args).unwrap();
        assert!(matches.subcommand_matches("coordination").is_some());
        assert!(
            Cli::try_parse_from([
                "coven",
                "coordination",
                verb,
                "--workspace",
                ".",
                "--request",
                "q.json"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "coven",
                "coordination",
                verb,
                "--workspace",
                ".",
                "--request",
                "q.json",
                "--trust-local-operator"
            ])
            .is_err()
        );
    }
    for verb in ["dispatch", "run", "repair", "migrate"] {
        assert!(Cli::try_parse_from(["coven", "coordination", verb]).is_err());
    }
}
