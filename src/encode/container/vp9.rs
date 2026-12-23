//! VP9 (libvpx-vp9 WebM) decode to 8-bit 4:2:0 I420 frames.
use super::*;
use rvp9_core::bitstream::{BitDepth, ChromaFormat, FrameKind};
use rvp9_decoder::Decoder;
use std::num::NonZeroUsize;

const MAX_PIXELS: u64 = 8_294_400;

fn invalid(what: &str, e: impl std::fmt::Debug) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{what}: {e:?}"))
}
fn bounded(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && u64::from(w) * u64::from(h) <= MAX_PIXELS
}
fn copy_plane(
    out: &mut Vec<u8>,
    data: &[u8],
    stride: usize,
    (w, h): (usize, usize),
) -> io::Result<()> {
    for row in 0..h {
        let line = row
            .checked_mul(stride)
            .and_then(|start| data.get(start..start.checked_add(w)?))
            .ok_or_else(|| bad("short VP9 plane"))?;
        out.extend_from_slice(line);
    }
    Ok(())
}

pub(super) fn decode(
    r: &mut (impl Read + Seek),
    t: &Track,
    mut emit: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    if !bounded(t.width, t.height) {
        return Err(bad("VP9 dimensions too large"));
    }
    let (w, h) = (t.width as usize, t.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut dec = Decoder::try_with_threads(NonZeroUsize::MIN)?;
    let mut out = Vec::with_capacity(w * h + 2 * cw * ch);
    for p in &t.packets {
        let data = packet(r, p)?;
        let parsed = dec
            .parse_packet(&data)
            .map_err(|e| invalid("bad VP9 packet", e))?;
        // libvpx emits only the last component; hidden refs may precede it.
        let visible = parsed
            .frames()
            .iter()
            .filter(|f| {
                f.header.show_frame || matches!(f.header.kind, FrameKind::ShowExistingFrame { .. })
            })
            .count();
        if visible != 1 || parsed.output_frame_index() != parsed.count().checked_sub(1) {
            return Err(bad("VP9 packet must hold exactly one visible frame"));
        }
        let mut shown = None;
        for frame in parsed {
            if !matches!(frame.header.kind, FrameKind::ShowExistingFrame { .. }) {
                if !matches!(frame.header.bit_depth, BitDepth::Eight)
                    || !matches!(frame.header.chroma, ChromaFormat::Yuv420)
                {
                    return Err(bad("VP9 must be 8-bit 4:2:0"));
                }
                if !bounded(frame.header.width, frame.header.height) {
                    return Err(bad("VP9 frame too large"));
                }
            }
            shown = Some(
                dec.decode_frame(&frame)
                    .map_err(|e| invalid("bad VP9 frame", e))?,
            );
        }
        let buf = shown.ok_or_else(|| bad("empty VP9 packet"))?;
        let (y, u, v) = (buf.y_plane(), buf.u_plane(), buf.v_plane());
        if (buf.width(), buf.height()) != (t.width, t.height)
            || (buf.chroma_width() as usize, buf.chroma_height() as usize) != (cw, ch)
        {
            return Err(bad("VP9 size mismatch"));
        }
        out.clear();
        copy_plane(&mut out, y.data(), y.stride(), (w, h))?;
        copy_plane(&mut out, u.data(), u.stride(), (cw, ch))?;
        copy_plane(&mut out, v.data(), v.stride(), (cw, ch))?;
        emit(&out)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn track(width: u32, height: u32, size: u32) -> Track {
        Track {
            number: 1,
            codec: "V_VP9".into(),
            private: vec![],
            width,
            height,
            default_ns: 0,
            delay_ns: 0,
            packets: vec![Packet {
                offset: 0,
                size,
                pts_ns: 0,
            }],
        }
    }
    fn run(bytes: &[u8], t: &Track) -> (io::Result<()>, usize) {
        let mut frames = 0;
        let res = decode(&mut Cursor::new(bytes.to_vec()), t, |_| {
            frames += 1;
            Ok(())
        });
        (res, frames)
    }

    #[test]
    fn garbage_packet_is_invalid_data_without_frames() {
        let (res, frames) = run(&[0xff; 32], &track(64, 64, 32));
        assert_eq!(res.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(frames, 0);
    }
    #[test]
    fn truncated_packet_is_rejected() {
        let (res, frames) = run(&[0x82, 0x49], &track(64, 64, 2));
        assert!(res.is_err());
        assert_eq!(frames, 0);
    }
    #[test]
    fn short_file_for_declared_packet_is_an_error() {
        let (res, frames) = run(&[0; 4], &track(64, 64, 32));
        assert!(res.is_err());
        assert_eq!(frames, 0);
    }
    #[test]
    fn zero_sized_packet_is_rejected() {
        let (res, _) = run(&[], &track(64, 64, 0));
        assert_eq!(res.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
    #[test]
    fn oversized_dimensions_are_rejected_before_decoding() {
        let (res, frames) = run(&[0; 8], &track(8192, 8192, 8));
        assert_eq!(res.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(frames, 0);
    }
}
