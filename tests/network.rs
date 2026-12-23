use futures::TryStreamExt;
use std::{process::Command, time::Duration};
#[test]
#[ignore = "requires ffmpeg and loopback UDP"]
fn srt_transport() {
    transport("send-ffmpeg");
    transport("send");
}
fn transport(command: &str) {
    let d = std::env::temp_dir().join(format!("ff9s-{}", std::process::id()));
    std::fs::create_dir(&d).unwrap();
    ff::encode::encode(
        &vec![103; 64 * 64 * 3 / 2 * 25][..],
        std::fs::File::create_new(d.join("i.mp4")).unwrap(),
        64,
        64,
        25,
    )
    .unwrap();
    let address = std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let listener = runtime.spawn(async move {
        let mut socket = srt_tokio::SrtSocket::builder()
            .listen_on(address)
            .await
            .unwrap();
        let mut stream = Vec::new();
        while let Some((_, packet)) = socket.try_next().await.unwrap() {
            stream.extend_from_slice(&packet);
        }
        stream
    });
    let result = Command::new(env!("CARGO_BIN_EXE_ff"))
        .current_dir(&d)
        .args([command, "i.mp4", &format!("srt://{address}")])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let stream = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), listener)
            .await
            .unwrap()
            .unwrap()
    });
    assert!(
        !stream.is_empty()
            && stream.len().is_multiple_of(188)
            && stream.as_chunks::<188>().0.iter().all(|p| p[0] == 0x47)
    );
    std::fs::write(d.join("received.ts"), stream).unwrap();
    let out = Command::new("ffmpeg")
        .current_dir(&d)
        .args([
            "-v",
            "error",
            "-xerror",
            "-i",
            "received.ts",
            "-f",
            "rawvideo",
            "-",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout.len(), 64 * 64 * 3 / 2 * 25);
    std::fs::remove_dir_all(d).unwrap();
}
