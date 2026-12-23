use super::*;
use crate::mp4::demux::{
    append_nals, avc_config,
    stream::packets::{Input, Packet},
};
use futures::SinkExt;
use oxideav_rtmp::{RtmpClient, VideoTag};
use std::{
    io::Write,
    time::{Duration, Instant},
};
fn invalid(s: &'static str) -> Error {
    Error::new(ErrorKind::InvalidData, s)
}
fn adts(asc: &[u8], raw: &[u8]) -> io::Result<Vec<u8>> {
    let len = raw.len() + 7;
    if asc.len() < 2 || asc[0] >> 3 != 2 || len > 8191 {
        return Err(invalid("invalid AAC-LC packet"));
    }
    let rate = ((asc[0] & 7) << 1) | (asc[1] >> 7);
    let channels = (asc[1] >> 3) & 15;
    if rate > 12 || !(1..=7).contains(&channels) {
        return Err(invalid("invalid AAC layout"));
    }
    let mut bytes = vec![
        255,
        241,
        64 | (rate << 2) | (channels >> 2),
        (channels << 6) | ((len >> 11) as u8),
        (len >> 3) as u8,
        ((len as u8) << 5) | 31,
        252,
    ];
    bytes.extend_from_slice(raw);
    Ok(bytes)
}
fn pace(start: Instant, time: u64) -> io::Result<()> {
    let due = Duration::from_micros(
        time.checked_mul(100)
            .ok_or_else(|| invalid("timestamp overflow"))?
            / 9,
    );
    let wait = due.saturating_sub(start.elapsed());
    if wait > Duration::from_secs(10) {
        return Err(invalid("stream timestamp gap"));
    }
    std::thread::sleep(wait);
    Ok(())
}
/// Remux a fixed-rate AVC MP4 and optional AAC-LC to MPEG-TS.
pub fn transport(src: &Path, out: impl Write) -> io::Result<()> {
    let mut input = Input::open(src)?;
    let mut out = out;
    let (width, header) = avc_config(&input.avcc)?;
    let mut mux = ts::Mux::new(&mut out, input.asc.is_some());
    while let Some(p) = input.next_packet()? {
        mux_packet(&mut mux, &p, width, &header, input.asc.as_deref())?;
    }
    out.flush()
}

fn mux_packet<W: Write>(
    mux: &mut ts::Mux<W>,
    p: &Packet,
    width: usize,
    header: &[u8],
    asc: Option<&[u8]>,
) -> io::Result<()> {
    if p.video {
        let mut annex = vec![0, 0, 0, 1, 9, 240];
        if p.key {
            annex.extend_from_slice(header);
        }
        append_nals(&p.data, width, &mut annex)?;
        mux.video(&annex, p.dts + 90000, p.pts + 90000, p.key)
    } else {
        let asc = asc.ok_or_else(|| invalid("missing AAC configuration"))?;
        mux.audio(&adts(asc, &p.data)?, p.pts + 90000)
    }
}

fn network(_: oxideav_rtmp::Error) -> Error {
    Error::other("RTMP publish failed")
}
fn next_key(mut read: impl FnMut() -> io::Result<Option<Packet>>) -> io::Result<Packet> {
    while let Some(p) = read()? {
        if p.video && p.key {
            return Ok(p);
        }
    }
    Err(Error::new(
        ErrorKind::UnexpectedEof,
        "RTMP disconnected without a later keyframe",
    ))
}

fn open_rtmp(input: &Input, url: &str) -> io::Result<RtmpClient> {
    let mut client = RtmpClient::connect(url).map_err(network)?;
    client
        .inner_mut()
        .set_write_timeout(Some(Duration::from_secs(10)))?;
    client
        .send_video_sequence_header(&input.avcc)
        .map_err(network)?;
    if let Some(asc) = &input.asc {
        client.send_audio_sequence_header(asc).map_err(network)?;
    }
    Ok(client)
}

fn publish_rtmp(mut input: Input, url: &str, retries: u8) -> io::Result<()> {
    let mut client = connect(retries, || open_rtmp(&input, url))?;
    let mut remaining = retries;
    let mut start = Instant::now();
    let mut base = 0;
    let mut pending = input.next_packet()?;
    while let Some(p) = pending {
        let elapsed = p
            .dts
            .checked_sub(base)
            .ok_or_else(|| invalid("RTMP time reversal"))?;
        pace(start, elapsed)?;
        match send_packet(&mut client, p, elapsed) {
            Ok(()) => pending = input.next_packet()?,
            Err(e) if remaining == 0 || e.kind() != ErrorKind::Other => return Err(e),
            Err(_) => {
                drop(client);
                let key = next_key(|| input.next_packet())?;
                base = key.dts;
                loop {
                    remaining -= 1;
                    std::thread::sleep(Duration::from_millis(100));
                    match open_rtmp(&input, url) {
                        Ok(c) => {
                            client = c;
                            break;
                        }
                        Err(e) if remaining == 0 => return Err(e),
                        Err(_) => continue,
                    }
                }
                start = Instant::now();
                pending = Some(key);
            }
        }
    }
    client.close().map_err(network)
}
fn send_packet(client: &mut RtmpClient, p: Packet, elapsed: u64) -> io::Result<()> {
    let ms = u32::try_from(elapsed / 90).map_err(|_| invalid("RTMP time overflow"))?;
    if p.data.len() > 0xff_ffff - 5 {
        return Err(invalid("RTMP packet too large"));
    }
    if p.video {
        let offset = (p.pts / 90) as i64 - (p.dts / 90) as i64;
        if !(-8388608..8388608).contains(&offset) {
            return Err(invalid("invalid RTMP CTS"));
        }
        let tag = VideoTag::default()
            .with_codec_id(7)
            .with_avc_packet_type(Some(1))
            .with_frame_type(if p.key { 1 } else { 2 })
            .with_composition_time(offset as i32)
            .with_body(p.data);
        client.send_video_tag(ms, &tag).map_err(network)?;
    } else {
        client.send_audio(ms, &p.data).map_err(network)?;
    }
    Ok(())
}
/// Publish a local AVC/AAC file using native RTMP or SRT.
pub fn broadcast(src: &Path, url: &str) -> io::Result<()> {
    broadcast_retry(src, url, 0)
}

fn connect<T>(retries: u8, mut open: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    if retries > 5 {
        return Err(Error::new(ErrorKind::InvalidInput, "expected 0..5 retries"));
    }
    for i in 0..retries {
        if let Ok(client) = open() {
            return Ok(client);
        }
        std::thread::sleep(Duration::from_millis(100 << i));
    }
    open()
}

fn srt_connect<T>(
    remaining: &mut u8,
    initial: bool,
    mut open: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    if initial {
        match open() {
            Ok(socket) => return Ok(socket),
            Err(e) if *remaining == 0 => return Err(e),
            Err(_) => {}
        }
    }
    while *remaining > 0 {
        *remaining -= 1;
        std::thread::sleep(Duration::from_millis(100));
        match open() {
            Ok(socket) => return Ok(socket),
            Err(e) if *remaining == 0 => return Err(e),
            Err(_) => {}
        }
    }
    Err(Error::other("SRT retry budget exhausted"))
}

fn publish_srt(mut input: Input, addr: &str, retries: u8) -> io::Result<()> {
    if retries > 5 {
        return Err(Error::new(ErrorKind::InvalidInput, "expected 0..5 retries"));
    }
    let (width, header) = avc_config(&input.avcc)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let mut open = || {
        runtime.block_on(async {
            tokio::time::timeout(
                Duration::from_secs(10),
                srt_tokio::SrtSocket::builder().call(addr, None),
            )
            .await?
        })
    };
    let mut remaining = retries;
    let mut socket = srt_connect(&mut remaining, true, &mut open)?;
    let mut mux = ts::Mux::new(Vec::new(), input.asc.is_some());
    let mut start = Instant::now();
    let mut base = 0;
    let mut pending = input.next_packet()?;
    while let Some(p) = pending {
        let elapsed = p
            .dts
            .checked_sub(base)
            .ok_or_else(|| invalid("SRT time reversal"))?;
        pace(start, elapsed)?;
        mux_packet(&mut mux, &p, width, &header, input.asc.as_deref())?;
        let bytes = mux.buffer();
        let sent = runtime.block_on(async {
            for chunk in bytes.chunks(188 * 7) {
                tokio::time::timeout(
                    Duration::from_secs(10),
                    socket.send((Instant::now(), chunk.to_vec().into())),
                )
                .await??;
            }
            Ok::<(), io::Error>(())
        });
        bytes.clear();
        match sent {
            Ok(()) => pending = input.next_packet()?,
            Err(e) if remaining == 0 => return Err(e),
            Err(_) => {
                drop(socket);
                let key = next_key(|| input.next_packet()).map_err(|e| {
                    if e.kind() == ErrorKind::UnexpectedEof {
                        Error::new(
                            ErrorKind::UnexpectedEof,
                            "SRT disconnected without a later keyframe",
                        )
                    } else {
                        e
                    }
                })?;
                socket = srt_connect(&mut remaining, false, &mut open)?;
                mux = ts::Mux::new(Vec::new(), input.asc.is_some());
                base = key.dts;
                start = Instant::now();
                pending = Some(key);
            }
        }
    }
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), socket.close_and_finish()).await??;
        Ok(())
    })
}

/// Retry connections and resume at the next keyframe after a send failure.
pub fn broadcast_retry(src: &Path, url: &str, retries: u8) -> io::Result<()> {
    let addr = send::destination(url)?;
    let input = Input::open(src)?;
    let Some(addr) = addr else {
        return publish_rtmp(input, url, retries);
    };
    publish_srt(input, addr, retries)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn srt_retry_budget_is_shared_across_connections() {
        let mut remaining = 2;
        let mut calls = 0;
        let mut open = || {
            calls += 1;
            if calls == 1 {
                Err(Error::other("offline"))
            } else {
                Ok(())
            }
        };
        srt_connect(&mut remaining, true, &mut open).unwrap();
        assert_eq!(remaining, 1);
        srt_connect(&mut remaining, false, &mut open).unwrap();
        assert_eq!(remaining, 0);
        assert!(srt_connect(&mut remaining, false, &mut open).is_err());
        assert_eq!(calls, 3);
    }
    #[test]
    fn fresh_srt_mux_starts_with_tables_and_key_configuration() {
        let header = [0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2];
        let packet = Packet {
            video: true,
            key: true,
            dts: 0,
            pts: 0,
            data: vec![0, 0, 0, 2, 0x65, 3],
        };
        let mut output = Vec::new();
        let mut mux = ts::Mux::new(&mut output, false);
        mux_packet(&mut mux, &packet, 4, &header, None).unwrap();
        assert_eq!(&output[..3], &[0x47, 0x40, 0]);
        assert_eq!(&output[188..191], &[0x47, 0x50, 0]);
        assert!(output.windows(header.len()).any(|w| w == header));
        assert!(output.windows(6).any(|w| w == [0, 0, 0, 1, 0x65, 3]));
    }
    #[test]
    fn restart_skips_audio_and_delta() {
        let mut packets = [(false, true), (true, false), (true, true), (true, true)].into_iter();
        let next = next_key(|| {
            Ok(packets.next().map(|(video, key)| Packet {
                video,
                key,
                dts: 9000,
                pts: 9000,
                data: vec![],
            }))
        })
        .unwrap();
        assert!(next.key && next.video);
        assert_eq!(packets.len(), 1);
        assert!(next_key(|| Ok(None)).is_err());
    }
    #[test]
    fn connections_are_bounded() {
        let mut calls = 0;
        let result = connect(2, || {
            calls += 1;
            if calls < 3 {
                Err(Error::other("offline"))
            } else {
                Ok(7)
            }
        });
        assert_eq!(result.unwrap(), 7);
        assert_eq!(calls, 3);
        assert!(connect(6, || -> io::Result<()> { panic!() }).is_err());
        let mut attempts = 0;
        assert!(
            connect(1, || {
                attempts += 1;
                Err::<(), _>(Error::other("offline"))
            })
            .is_err()
        );
        assert_eq!(attempts, 2);
    }
    #[test]
    fn wraps_aac() {
        assert_eq!(
            adts(&[0x11, 0x90], &[8]).unwrap(),
            [255, 241, 76, 128, 1, 31, 252, 8]
        );
        assert!(adts(&[0x11, 0x90], &[0; 8192]).is_err());
        assert!(adts(&[], &[]).is_err());
    }
}
