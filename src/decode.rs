use crate::mp4::demux::{avc_index, hevc};
use std::collections::BTreeMap;
use std::io::{self, Read, Seek, Write};

const MAX_PENDING_FRAMES: usize = 16;
const MAX_PENDING_BYTES: usize = 128 * 1024 * 1024;
const MAX_PIXELS: usize = 16 * 1024 * 1024;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[derive(Default)]
struct Reorder {
    next: u32,
    pending: BTreeMap<u32, Vec<u8>>,
    bytes: usize,
}

impl Reorder {
    fn push(
        &mut self,
        rank: u32,
        frame: Vec<u8>,
        out: &mut impl FnMut(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<()> {
        if rank < self.next || self.pending.contains_key(&rank) {
            return Err(invalid("duplicate display rank"));
        }
        if rank == self.next {
            out(frame)?;
            self.next = self
                .next
                .checked_add(1)
                .ok_or_else(|| invalid("too many frames"))?;
            while let Some(frame) = self.pending.remove(&self.next) {
                self.bytes -= frame.len();
                out(frame)?;
                self.next = self
                    .next
                    .checked_add(1)
                    .ok_or_else(|| invalid("too many frames"))?;
            }
        } else {
            let bytes = self
                .bytes
                .checked_add(frame.len())
                .ok_or_else(|| invalid("pending frame size overflow"))?;
            if self.pending.len() >= MAX_PENDING_FRAMES || bytes > MAX_PENDING_BYTES {
                return Err(invalid("display reorder limit exceeded"));
            }
            self.bytes = bytes;
            self.pending.insert(rank, frame);
        }
        Ok(())
    }

    fn finish(&self) -> io::Result<()> {
        if self.next == 0 || !self.pending.is_empty() {
            return Err(invalid("missing decoded frame or display rank"));
        }
        Ok(())
    }
}

fn frame_size(width: usize, height: usize, y: usize, u: usize, v: usize) -> io::Result<usize> {
    if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(invalid("invalid decoded frame dimensions"));
    }
    let pixels = width
        .checked_mul(height)
        .filter(|&n| n <= MAX_PIXELS)
        .ok_or_else(|| invalid("decoded frame exceeds pixel limit"))?;
    if y != pixels || u != pixels / 4 || v != pixels / 4 {
        return Err(invalid("invalid decoded frame planes"));
    }
    Ok(pixels + pixels / 2)
}

// The MP4 demuxer emits four-byte Annex-B start codes for each NAL unit.
fn validate_au(data: &[u8]) -> io::Result<()> {
    const START: &[u8] = &[0, 0, 0, 1];
    if !data.starts_with(START) {
        return Err(invalid("invalid Annex-B access unit"));
    }
    let mut pos = 4;
    let mut slices = 0;
    while pos < data.len() {
        let end = data[pos..]
            .windows(4)
            .position(|w| w == START)
            .map_or(data.len(), |i| pos + i);
        let nal = &data[pos..end];
        let header = *nal.first().ok_or_else(|| invalid("empty NAL unit"))?;
        if header & 0x80 != 0 {
            return Err(invalid("invalid NAL header"));
        }
        if nal.windows(3).any(|w| w == [0, 0, 1]) {
            return Err(invalid("unexpected Annex-B start code inside NAL"));
        }
        match header & 31 {
            1 | 5 => {
                slices += 1;
                // Exp-Golomb first_mb_in_slice == 0 is encoded as a single 1 bit.
                if nal.get(1).is_none_or(|b| (b & 0x80 != 0) != (slices == 1)) {
                    return Err(invalid("unexpected first macroblock in slice"));
                }
            }
            7 => check_sps(&nal[1..])?,
            6 | 8..=12 => {}
            _ => return Err(invalid("unsupported NAL unit")),
        }
        pos = if end == data.len() { end } else { end + 4 };
        if end != data.len() && pos == data.len() {
            return Err(invalid("empty NAL unit"));
        }
    }
    if slices == 0 {
        return Err(invalid("missing slice"));
    }
    Ok(())
}

fn check_sps(ebsp: &[u8]) -> io::Result<()> {
    let mut rbsp = Vec::with_capacity(ebsp.len());
    let mut zeros = 0;
    let mut i = 0;
    while i < ebsp.len() {
        let byte = ebsp[i];
        if zeros >= 2 && byte == 3 && ebsp.get(i + 1).is_some_and(|&b| b <= 3) {
            zeros = 0;
            i += 1;
            continue;
        }
        rbsp.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        i += 1;
    }
    let sps = std::panic::catch_unwind(|| rusty_h264_decoder::Sps::parse(&rbsp))
        .map_err(|_| invalid("malformed SPS"))?
        .map_err(|e| invalid(format!("invalid SPS: {e}")))?;
    if sps.frame_crop_left != 0 || sps.frame_crop_top != 0 {
        return Err(invalid("left or top cropping is unsupported"));
    }
    let pixels = sps
        .pic_width_in_mbs
        .checked_mul(sps.pic_height_in_mbs)
        .and_then(|n| n.checked_mul(256))
        .ok_or_else(|| invalid("coded frame size overflow"))?;
    if pixels > MAX_PIXELS {
        return Err(invalid("coded frame exceeds pixel limit"));
    }
    Ok(())
}

/// Decode an AVC track to tightly packed, display-ordered planar YUV420.
pub fn decode(input: impl Read + Seek, mut output: impl Write, track: u32) -> io::Result<()> {
    decode_frames(input, track, |_, _, frame| output.write_all(frame))
}

/// Write coded-orientation, constant-rate video to a non-seekable Y4M sink.
pub fn y4m(mut input: impl Read + Seek, mut out: impl Write) -> io::Result<()> {
    let plan = crate::mp4::demux::timeline::read(&mut input, None, true)?;
    if plan
        .ends
        .iter()
        .enumerate()
        .any(|(i, &n)| n as usize != i + 1)
    {
        return Err(invalid("irregular presentation times"));
    }
    let mut count = 0;
    decode_frames(input, plan.video, |w, h, frame| {
        if count == 0 {
            writeln!(
                out,
                "YUV4MPEG2 W{w} H{h} F{}:{} Ip A0:0 C420mpeg2",
                plan.rate.num, plan.rate.den
            )?;
        }
        out.write_all(b"FRAME\n")?;
        out.write_all(frame)?;
        count += 1;
        Ok(())
    })?;
    if count != plan.ends.len() {
        return Err(invalid("incomplete frame sequence"));
    }
    out.flush()
}

/// Calls `emit(width, height, frame)` for each display-ordered YUV420 frame of an AVC or HEVC
/// track. Ten-bit and HDR HEVC is converted to 8-bit SDR.
pub(crate) fn decode_frames(
    input: impl Read + Seek,
    track: u32,
    mut emit: impl FnMut(usize, usize, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    decode_owned(input, track, |w, h, f| emit(w, h, &f))
}

pub(crate) fn decode_owned(
    mut input: impl Read + Seek,
    track: u32,
    emit: impl FnMut(usize, usize, Vec<u8>) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(format) = hevc::format(&mut input, track)? {
        return decode_hevc(input, track, format, 0, emit);
    }
    decode_units(|visit| crate::mp4::avc_samples(input, track, visit), emit)
}

/// Like `decode_owned`, but emits only from display rank `first` and decodes only from the
/// keyframe before it.
pub(crate) fn decode_from(
    mut input: impl Read + Seek,
    track: u32,
    first: usize,
    mut emit: impl FnMut(usize, usize, Vec<u8>) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(format) = hevc::format(&mut input, track)? {
        return decode_hevc(input, track, format, first, emit);
    }
    let index = avc_index(&mut input, track)?;
    let start = index.restart(&mut input, first)?;
    let mut skip = first - start;
    decode_units(
        |visit| {
            (start..index.ranks.len()).try_for_each(|i| {
                let unit = index.read(&mut input, i, i == start)?;
                visit(&unit, index.ranks[i] - start as u32)
            })
        },
        |w, h, data| {
            if skip > 0 {
                skip -= 1;
                return Ok(());
            }
            emit(w, h, data)
        },
    )
}

fn decode_hevc(
    input: impl Read + Seek,
    track: u32,
    format: hevc::Format,
    first: usize,
    mut emit: impl FnMut(usize, usize, Vec<u8>) -> io::Result<()>,
) -> io::Result<()> {
    if !format.ten {
        return hevc::software_hevc_from(input, track, false, first, |w, h, data| {
            emit(w, h, data.to_vec())
        });
    }
    let sdr = crate::tonemap::Sdr::new(format.transfer);
    hevc::software_hevc_from(input, track, true, first, |w, h, data| {
        emit(w, h, sdr.convert(w, h, data)?)
    })
}

type Visit<'a> = dyn FnMut(&[u8], u32) -> io::Result<()> + 'a;
pub(crate) fn decode_units(
    source: impl FnOnce(&mut Visit<'_>) -> io::Result<()>,
    mut emit: impl FnMut(usize, usize, Vec<u8>) -> io::Result<()>,
) -> io::Result<()> {
    let mut decoder = rusty_h264_decoder::Decoder::new();
    let mut queue = Reorder::default();
    let mut dimensions = None;
    source(&mut |annex_b, rank| {
        validate_au(annex_b)?;
        let frame =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decoder.decode(annex_b)))
                .map_err(|_| invalid("decoder rejected malformed access unit"))?
                .map_err(|e| invalid(format!("H.264 decode failed: {e}")))?
                .ok_or_else(|| invalid("access unit did not produce a frame"))?;
        let size = frame_size(
            frame.width,
            frame.height,
            frame.y.len(),
            frame.u.len(),
            frame.v.len(),
        )?;
        let dims = (frame.width, frame.height);
        if dimensions.is_some_and(|previous| previous != dims) {
            return Err(invalid("resolution change is unsupported"));
        }
        dimensions = Some(dims);
        let mut data = Vec::with_capacity(size);
        data.extend_from_slice(&frame.y);
        data.extend_from_slice(&frame.u);
        data.extend_from_slice(&frame.v);
        queue.push(rank, data, &mut |f| emit(dims.0, dims.1, f))
    })?;
    queue.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reordered_frames_are_written_in_display_order() {
        let mut q = Reorder::default();
        let mut frames = Vec::new();
        let mut out = |f: Vec<u8>| {
            frames.extend_from_slice(&f);
            Ok(())
        };
        q.push(2, vec![2], &mut out).unwrap();
        q.push(0, vec![0], &mut out).unwrap();
        q.push(1, vec![1], &mut out).unwrap();
        q.finish().unwrap();
        assert_eq!(frames, [0, 1, 2]);
    }

    #[test]
    fn duplicate_and_missing_ranks_are_rejected() {
        let mut q = Reorder::default();
        let mut out = |_: Vec<u8>| Ok(());
        q.push(1, vec![1], &mut out).unwrap();
        assert!(q.push(1, vec![1], &mut out).is_err());
        assert!(q.finish().is_err());
        let mut q = Reorder::default();
        q.push(0, vec![0], &mut out).unwrap();
        assert!(q.push(0, vec![0], &mut out).is_err());
    }

    #[test]
    fn queue_limits_are_enforced() {
        let mut q = Reorder::default();
        let mut out = |_: Vec<u8>| Ok(());
        for rank in 1..=16 {
            q.push(rank, vec![1], &mut out).unwrap();
        }
        assert!(q.push(17, vec![1], &mut out).is_err());
        let mut q = Reorder {
            bytes: MAX_PENDING_BYTES,
            ..Reorder::default()
        };
        assert!(q.push(1, vec![0], &mut out).is_err());
    }

    #[test]
    fn access_unit_requires_one_picture() {
        assert!(validate_au(&[0, 0, 0, 1, 0x65, 0x80, 0, 0, 0, 1, 0x65, 0x40]).is_ok());
        assert!(validate_au(&[0, 0, 0, 1, 0x09, 0xf0]).is_err());
        assert!(validate_au(&[0, 0, 0, 1, 0x65, 0x80, 0, 0, 0, 1, 0x41, 0x80]).is_err());
        assert!(validate_au(&[0, 0, 0, 1, 0x65, 0x40]).is_err());
        assert!(validate_au(&[0, 0, 0, 1, 0x65, 0x80]).is_ok());
        assert!(validate_au(&[0, 0, 0, 1, 0x65, 0x80, 0, 0, 1, 0x41, 0x80]).is_err());
    }

    #[test]
    fn malformed_frame_dimensions_and_plane_lengths_are_rejected() {
        assert!(frame_size(0, 2, 0, 0, 0).is_err());
        assert!(frame_size(3, 2, 6, 1, 1).is_err());
        assert!(frame_size(4098, 4096, 0, 0, 0).is_err());
        assert!(frame_size(2, 2, 4, 1, 0).is_err());
        assert_eq!(frame_size(2, 2, 4, 1, 1).unwrap(), 6);
    }
}
