//! AAC track construction for packets already validated by the demuxer.
use super::{MAX_SAMPLE, MAX_SAMPLES, atom, full, invalid, matrix, u16be, u32be, u64be};
use crate::mp4::Audio;
use std::io;

pub(crate) fn validate(audio: &Audio, ticks: u32, scale: u32) -> io::Result<u64> {
    timing(audio, ticks, scale, 0).map(|(duration, _)| duration)
}

// Return media duration (audio samples) and presentation duration (movie ticks).
pub(super) fn timing(
    audio: &Audio,
    ticks: u32,
    scale: u32,
    tolerance: u32,
) -> io::Result<(u64, u32)> {
    if audio.scale == 0
        || audio.samples.is_empty()
        || audio.samples.len() > MAX_SAMPLES
        || audio.runs.is_empty()
        || audio.runs.len() > MAX_SAMPLES
        || audio.entry.len() < 36
        || audio.entry.len() > MAX_SAMPLE
        || &audio.entry[4..8] != b"mp4a"
        || u32::from_be_bytes(audio.entry[..4].try_into().unwrap()) as usize != audio.entry.len()
    {
        return Err(invalid("invalid audio metadata"));
    }
    if audio
        .samples
        .iter()
        .any(|&(offset, size)| size == 0 || offset.checked_add(u64::from(size)).is_none())
    {
        return Err(invalid("invalid audio sample"));
    }
    let mut count = 0u64;
    let mut duration = 0u64;
    for &(n, delta) in &audio.runs {
        if n == 0 || delta == 0 {
            return Err(invalid("invalid audio timing"));
        }
        count = count
            .checked_add(u64::from(n))
            .ok_or_else(|| invalid("audio sample count overflow"))?;
        duration = duration
            .checked_add(u64::from(n) * u64::from(delta))
            .ok_or_else(|| invalid("audio duration overflow"))?;
    }
    if count != audio.samples.len() as u64 || duration < u64::from(audio.priming) {
        return Err(invalid("audio sample timing mismatch"));
    }
    let audible = u128::from(duration - u64::from(audio.priming));
    let scaled = audible * u128::from(scale);
    let units = u128::from(audio.scale);
    let difference = scaled.abs_diff(u128::from(ticks) * units);
    if difference * 1000 <= u128::from(scale) * units {
        return Ok((duration, ticks));
    }
    // Fractional CFR inputs may end up to one picture apart. Keep the
    // real AAC end instead of stretching or clipping the edit to video.
    if difference > u128::from(tolerance) * units {
        return Err(invalid("audio and video duration mismatch"));
    }
    let end = u32::try_from((scaled + units / 2) / units)
        .ok()
        .filter(|&n| n > 0 && n < u32::MAX)
        .ok_or_else(|| invalid("invalid audio track duration"))?;
    Ok((duration, end))
}

pub(crate) fn track(audio: &Audio, offset: u64, duration: u64, frames: u32) -> Vec<u8> {
    let mut tkhd = vec![0; 8];
    u32be(&mut tkhd, 2);
    u32be(&mut tkhd, 0);
    u32be(&mut tkhd, frames);
    tkhd.extend_from_slice(&[0; 8]);
    u16be(&mut tkhd, 0);
    u16be(&mut tkhd, 0);
    u16be(&mut tkhd, 0x100);
    u16be(&mut tkhd, 0);
    matrix(&mut tkhd);
    u32be(&mut tkhd, 0);
    u32be(&mut tkhd, 0);

    let mut elst = Vec::new();
    u32be(&mut elst, 1);
    let edit = if audio.priming <= i32::MAX as u32 {
        u32be(&mut elst, frames);
        u32be(&mut elst, audio.priming);
        u16be(&mut elst, 1);
        u16be(&mut elst, 0);
        full(b"elst", 0, &elst)
    } else {
        u64be(&mut elst, u64::from(frames));
        u64be(&mut elst, u64::from(audio.priming));
        u16be(&mut elst, 1);
        u16be(&mut elst, 0);
        full(b"elst", 0x01000000, &elst)
    };

    let mut mdhd = Vec::new();
    let version = if duration < u64::from(u32::MAX) {
        mdhd.extend_from_slice(&[0; 8]);
        u32be(&mut mdhd, audio.scale);
        u32be(&mut mdhd, duration as u32);
        0
    } else {
        mdhd.extend_from_slice(&[0; 16]);
        u32be(&mut mdhd, audio.scale);
        u64be(&mut mdhd, duration);
        0x01000000
    };
    u16be(&mut mdhd, 0x55c4);
    u16be(&mut mdhd, 0);
    let mut hdlr = vec![0; 4];
    hdlr.extend_from_slice(b"soun");
    hdlr.extend_from_slice(&[0; 12]);
    hdlr.extend_from_slice(b"SoundHandler\0");
    let mut dref = 1u32.to_be_bytes().to_vec();
    dref.extend(full(b"url ", 1, &[]));
    let dinf = atom(b"dinf", &full(b"dref", 0, &dref));
    let mut minf = full(b"smhd", 0, &[0; 4]);
    minf.extend(dinf);
    minf.extend(atom(b"stbl", &sample_table(audio, offset)));
    let mut mdia = full(b"mdhd", version, &mdhd);
    mdia.extend(full(b"hdlr", 0, &hdlr));
    mdia.extend(atom(b"minf", &minf));
    let mut trak = full(b"tkhd", 7, &tkhd);
    trak.extend(atom(b"edts", &edit));
    trak.extend(atom(b"mdia", &mdia));
    atom(b"trak", &trak)
}

fn sample_table(audio: &Audio, offset: u64) -> Vec<u8> {
    let mut stsd = 1u32.to_be_bytes().to_vec();
    stsd.extend_from_slice(&audio.entry);
    let mut stbl = full(b"stsd", 0, &stsd);
    let mut stts = Vec::new();
    u32be(&mut stts, audio.runs.len() as u32);
    for &(count, delta) in &audio.runs {
        u32be(&mut stts, count);
        u32be(&mut stts, delta);
    }
    stbl.extend(full(b"stts", 0, &stts));
    let mut stsc = Vec::new();
    for n in [1, 1, audio.samples.len() as u32, 1] {
        u32be(&mut stsc, n);
    }
    stbl.extend(full(b"stsc", 0, &stsc));
    let mut stsz = Vec::new();
    u32be(&mut stsz, 0);
    u32be(&mut stsz, audio.samples.len() as u32);
    for &(_, size) in &audio.samples {
        u32be(&mut stsz, size);
    }
    stbl.extend(full(b"stsz", 0, &stsz));
    let mut co64 = 1u32.to_be_bytes().to_vec();
    u64be(&mut co64, offset);
    stbl.extend(full(b"co64", 0, &co64));
    stbl
}
