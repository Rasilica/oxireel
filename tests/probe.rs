use std::{fs, process::Command};

fn wav() -> Vec<u8> {
    let mut bytes = b"RIFF\xAE\x3E\0\0WAVEJUNK\x01\0\0\0x\0fmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x80\x3e\0\0".to_vec();
    bytes.resize(54 + 16000, 0);
    bytes
}

#[test]
fn probes_pcm_and_skips_padded_metadata() {
    let file = std::env::temp_dir().join(format!("ff-test-{}.wav", std::process::id()));
    let mut handle = fs::File::create_new(&file).unwrap();
    std::io::Write::write_all(&mut handle, &wav()).unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_ff"))
            .arg("probe")
            .arg(&file)
            .output()
            .unwrap()
    };
    let ok = run();
    handle.set_len(100).unwrap();
    let bad = run();
    fs::remove_file(file).unwrap();
    assert!(ok.status.success());
    assert_eq!(
        String::from_utf8(ok.stdout).unwrap(),
        "{\"format\":\"wav\",\"codec\":\"pcm_s16le\",\"sample_rate\":8000,\"channels\":1,\"frames\":8000,\"duration_ms\":1000}\n"
    );
    assert!(!bad.status.success());
    assert!(bad.stdout.is_empty());
    assert!(!bad.stderr.is_empty());
}

#[test]
fn rejects_bad_arguments_and_missing_file() {
    for args in [
        vec![],
        vec!["info", "x"],
        vec!["probe", "missing.wav"],
        vec!["probe", "x", "y"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_ff"))
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(!out.stderr.is_empty());
    }
}
