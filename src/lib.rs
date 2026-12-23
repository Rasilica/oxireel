//! Inspect and trim 16-bit PCM WAVE files, transform 24-bit BMP images on the CPU or GPU,
//! and probe, decode, encode, remux, transcode, edit, and color-invert MP4 files.
pub mod audio;
pub mod batch;
pub mod bmp;
pub mod decode;
pub mod delivery;
pub mod encode;
pub mod frames;
mod gpu;
pub use gpu::{adjust as adjust_luma, resize as resize_gpu};
pub mod hardware;
pub mod hevc;
pub mod hevc_encode;
pub mod import;
mod matroska;
pub mod mp4;
pub mod music;
pub mod package;
pub mod quality;
pub mod studio;
pub mod subtitles;
pub mod thumbnail;
pub mod tonemap;
pub mod video;
#[cfg(feature = "webm")]
pub mod webm;

use std::io::{self, Error, ErrorKind, Read, Seek, SeekFrom, Write};
use std::num::NonZeroU32;

#[derive(Debug)]
pub struct AudioInfo {
    pub sample_rate: NonZeroU32,
    pub channels: u16,
    pub frames: u32,
}

impl AudioInfo {
    /// Whole milliseconds, rounded down.
    pub fn duration_ms(&self) -> u64 {
        u64::from(self.frames) * 1000 / u64::from(self.sample_rate.get())
    }
}

fn invalid(message: &'static str) -> Error {
    Error::new(ErrorKind::InvalidData, message)
}

fn read<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn format(input: &mut impl Read) -> io::Result<(NonZeroU32, u16, u16)> {
    let tag = u16::from_le_bytes(read(input)?);
    let channels = u16::from_le_bytes(read(input)?);
    let rate = u32::from_le_bytes(read(input)?);
    let bytes = u32::from_le_bytes(read(input)?);
    let block = u16::from_le_bytes(read(input)?);
    let bits = u16::from_le_bytes(read(input)?);
    if tag != 1 || bits != 16 {
        return Err(Error::new(ErrorKind::Unsupported, "expected 16-bit PCM"));
    }
    if channels == 0
        || channels.checked_mul(2) != Some(block)
        || rate.checked_mul(u32::from(block)) != Some(bytes)
    {
        return Err(invalid("inconsistent PCM layout"));
    }
    Ok((
        NonZeroU32::new(rate).ok_or_else(|| invalid("zero sample rate"))?,
        channels,
        block,
    ))
}

/// Reads the first data chunk's metadata. Requires a preceding fmt chunk.
/// The input is rewound and audio samples are skipped.
pub fn probe(mut input: impl Read + Seek) -> io::Result<AudioInfo> {
    let length = input.seek(SeekFrom::End(0))?;
    input.rewind()?;
    if read::<4>(&mut input)? != *b"RIFF" {
        return Err(invalid("expected RIFF"));
    }
    let end = 8 + u64::from(u32::from_le_bytes(read(&mut input)?));
    if end > length || read::<4>(&mut input)? != *b"WAVE" {
        return Err(invalid("truncated or invalid WAVE"));
    }
    let mut layout = None;
    let mut offset = 12;
    while offset + 8 <= end {
        let id = read::<4>(&mut input)?;
        let size = u32::from_le_bytes(read(&mut input)?);
        offset += 8 + u64::from(size) + u64::from(size % 2);
        if offset > end {
            return Err(invalid("chunk exceeds RIFF size"));
        }
        match &id {
            b"fmt " if size >= 16 && layout.is_none() => layout = Some(format(&mut input)?),
            b"fmt " => return Err(invalid("short or duplicate fmt chunk")),
            b"data" => {
                let (sample_rate, channels, block) =
                    layout.ok_or_else(|| invalid("missing fmt chunk"))?;
                if size % u32::from(block) != 0 {
                    return Err(invalid("incomplete PCM frame"));
                }
                return Ok(AudioInfo {
                    sample_rate,
                    channels,
                    frames: size / u32::from(block),
                });
            }
            _ => {}
        }
        input.seek(SeekFrom::Start(offset))?;
    }
    Err(invalid("missing data chunk"))
}

/// Writes the half-open interval as a canonical 16-bit PCM WAVE file.
/// Millisecond endpoints are rounded down to whole frames.
pub fn trim(
    mut input: impl Read + Seek,
    mut output: impl Write,
    start_ms: u64,
    end_ms: u64,
) -> io::Result<()> {
    let info = probe(&mut input)?;
    let data_start = input.stream_position()?;
    let bad_range = || Error::new(ErrorKind::InvalidInput, "invalid trim range");
    if start_ms >= end_ms {
        return Err(bad_range());
    }
    let rate = u64::from(info.sample_rate.get());
    let start = start_ms.checked_mul(rate).ok_or_else(bad_range)? / 1000;
    let end = end_ms.checked_mul(rate).ok_or_else(bad_range)? / 1000;
    if start >= end || end > u64::from(info.frames) {
        return Err(bad_range());
    }
    let block = u64::from(info.channels) * 2;
    let offset = start
        .checked_mul(block)
        .and_then(|n| data_start.checked_add(n))
        .ok_or_else(bad_range)?;
    let size = (end - start)
        .checked_mul(block)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(bad_range)?;
    let riff_size = size.checked_add(36).ok_or_else(bad_range)?;
    let byte_rate = info
        .sample_rate
        .get()
        .checked_mul(block as u32)
        .ok_or_else(bad_range)?;
    input.seek(SeekFrom::Start(offset))?;

    let mut header = Vec::with_capacity(44);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&riff_size.to_le_bytes());
    header.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0");
    header.extend_from_slice(&info.channels.to_le_bytes());
    header.extend_from_slice(&info.sample_rate.get().to_le_bytes());
    header.extend_from_slice(&byte_rate.to_le_bytes());
    header.extend_from_slice(&(block as u16).to_le_bytes());
    header.extend_from_slice(&16u16.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&size.to_le_bytes());
    output.write_all(&header)?;
    if io::copy(&mut input.take(u64::from(size)), &mut output)? != u64::from(size) {
        return Err(Error::new(ErrorKind::UnexpectedEof, "short PCM data"));
    }
    Ok(())
}
#[cfg(test)]
mod tests;
