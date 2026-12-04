use super::*;

#[test]
fn maximum_ascii_id_padding_uses_actual_canonical_escape_size() {
    let old = ExactRef {
        id: "\\".repeat(128),
        sha256: "0".repeat(64),
    };
    let worst = ExactRef {
        id: "\u{1}".repeat(128),
        sha256: "0".repeat(64),
    };
    assert_eq!(
        encode(&worst).unwrap().len() - encode(&old).unwrap().len(),
        512
    );
}
