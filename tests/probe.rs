use std::process::Command;

#[test]
fn rejects_bad_arguments_and_missing_file() {
    for args in [
        vec![],
        vec!["info", "x"],
        vec!["probe", "missing.mp4"],
        vec!["probe", "x", "y"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_oxireel"))
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(!out.stderr.is_empty());
    }
}
