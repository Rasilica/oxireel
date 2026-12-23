use super::*;
use futures::SinkExt;
use srt_tokio::SrtSocket;
use std::{
    io::Read,
    process::Stdio,
    time::{Duration, Instant},
};

pub(super) fn destination(url: &str) -> io::Result<Option<&str>> {
    let invalid = || {
        Error::new(
            ErrorKind::InvalidInput,
            "expected rtmp://host/app/key or srt://host:port",
        )
    };
    if url.len() > 2048
        || !url
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":/.-_~".contains(&b))
    {
        return Err(invalid());
    }
    let (scheme, rest) = url.split_once("://").ok_or_else(invalid)?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (host, port) = authority
        .split_once(':')
        .map_or((authority, None), |(h, p)| (h, Some(p)));
    if host.split('.').any(|s| {
        s.is_empty()
            || s.starts_with('-')
            || s.ends_with('-')
            || !s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    }) || port.is_some_and(|p| p.parse::<u16>().unwrap_or(0) == 0)
    {
        return Err(invalid());
    }
    match scheme {
        "rtmp"
            if path
                .split_once('/')
                .is_some_and(|(a, k)| !a.is_empty() && !k.is_empty()) =>
        {
            Ok(None)
        }
        "srt" if port.is_some() && authority == rest => Ok(Some(authority)),
        _ => Err(invalid()),
    }
}

/// Send AVC/AAC in real time. FFmpeg muxes FLV or MPEG-TS without transcoding.
pub fn send(src: &Path, url: &str) -> io::Result<()> {
    let addr = destination(url)?;
    let mut cmd = command();
    cmd.arg("-re").stderr(Stdio::null());
    let info = input(&mut cmd, src)?;
    if info.tracks.iter().any(|t| {
        matches!(t.kind, "video" | "audio")
            && !matches!(
                (t.kind, t.codec.as_str()),
                ("video", "avc1") | ("audio", "mp4a")
            )
    }) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "expected AVC and optional AAC",
        ));
    }
    cmd.args(["-map", "0:v:0", "-map", "0:a:0?", "-c", "copy"]);
    let Some(addr) = addr else {
        return finish(cmd.args(["-f", "flv", "-rw_timeout", "10000000", url]));
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let mut socket = tokio::time::timeout(
            Duration::from_secs(10),
            SrtSocket::builder().call(addr, None),
        )
        .await??;
        let mut child = cmd
            .args(["-f", "mpegts", "pipe:1"])
            .stdout(Stdio::piped())
            .spawn()?;
        let result = pump(child.stdout.take().unwrap(), &mut socket).await;
        if result.is_err() {
            let _ = child.kill();
        }
        let status = child.wait()?;
        result?;
        if !status.success() {
            return Err(Error::other("MPEG-TS mux failed"));
        }
        Ok(())
    })
}
pub(super) async fn pump(mut reader: impl Read, socket: &mut SrtSocket) -> io::Result<()> {
    let mut packet = [0; 188 * 7];
    loop {
        let mut n = 0;
        while n < packet.len() {
            let count = reader.read(&mut packet[n..])?;
            if count == 0 {
                break;
            }
            n += count;
        }
        if n == 0 {
            break;
        }
        if !n.is_multiple_of(188) {
            return Err(Error::other("truncated MPEG-TS"));
        }
        tokio::time::timeout(
            Duration::from_secs(10),
            socket.send((Instant::now(), packet[..n].to_vec().into())),
        )
        .await??;
    }
    tokio::time::timeout(Duration::from_secs(10), socket.close_and_finish()).await??;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn url_validation() {
        for url in [
            "file:///x",
            "srt://:4",
            "rtmp://example/key",
            "srt://localhost:65536",
            "srt://a:0",
            "rtmp://user@host/app/key",
            "srt://host:9?mode=listener",
        ] {
            assert!(destination(url).is_err());
        }
        assert_eq!(
            destination("srt://127.0.0.1:9000").unwrap(),
            Some("127.0.0.1:9000")
        );
        assert_eq!(destination("rtmp://localhost:1935/live/key").unwrap(), None);
    }
}
