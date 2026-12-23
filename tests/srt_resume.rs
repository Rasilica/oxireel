use futures::TryStreamExt;
use std::{fs, process::Command, time::Duration};
#[test]
#[ignore = "requires ffmpeg libx264 and loopback UDP"]
fn reconnect_srt() {
    let d = std::env::temp_dir().join(format!("ff13-srt-{}", std::process::id()));
    fs::create_dir(&d).unwrap();
    assert!(
        Command::new("ffmpeg")
            .current_dir(&d)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=320x180:r=25:d=6",
                "-f",
                "lavfi",
                "-i",
                "sine=d=6:r=48000",
                "-c:v",
                "libx264",
                "-bf",
                "0",
                "-g",
                "25",
                "-c:a",
                "aac",
                "input.mp4"
            ])
            .status()
            .unwrap()
            .success()
    );
    let addr = std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let listener = rt.spawn(async move {
        let mut first = srt_tokio::SrtSocket::builder()
            .listen_on(addr)
            .await
            .unwrap();
        for _ in 0..15 {
            first.try_next().await.unwrap().unwrap();
        }
        first.close_and_finish().await.unwrap();
        drop(first);
        tokio::time::sleep(Duration::from_millis(30)).await;
        let mut second = srt_tokio::SrtSocket::builder()
            .listen_on(addr)
            .await
            .unwrap();
        let mut bytes = vec![];
        while let Some((_, packet)) = second.try_next().await.unwrap() {
            bytes.extend_from_slice(&packet);
        }
        bytes
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_ff"))
        .current_dir(&d)
        .args(["send", "input.mp4", &format!("srt://{addr}"), "3"])
        .spawn()
        .unwrap();
    let result =
        rt.block_on(async { tokio::time::timeout(Duration::from_secs(22), listener).await });
    if !matches!(result, Ok(Ok(_))) {
        let _ = child.kill();
    }
    let status = child.wait().unwrap();
    let data = result.unwrap().unwrap();
    assert!(status.success());
    assert!(data.starts_with(&[0x47, 0x40, 0]));
    fs::write(d.join("resume.ts"), data).unwrap();
    let out = Command::new("ffmpeg")
        .current_dir(&d)
        .args([
            "-v",
            "error",
            "-xerror",
            "-i",
            "resume.ts",
            "-map",
            "0:v",
            "-f",
            "rawvideo",
            "-",
            "-map",
            "0:a",
            "-f",
            "null",
            "-",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let n = out.stdout.len() / (320 * 180 * 3 / 2);
    assert!((1..150).contains(&n) && n.is_multiple_of(25), "frames {n}");
    fs::remove_dir_all(d).unwrap();
}
