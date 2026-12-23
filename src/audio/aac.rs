use std::io::{self, Read, Seek, SeekFrom, Write};
use symphonia_codec_aac::AacDecoder;
use symphonia_core::{
    audio::{AudioBufferRef, Signal},
    codecs::{CODEC_TYPE_AAC, CodecParameters, Decoder, DecoderOptions},
    formats::Packet,
};

use crate::mp4::Audio;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn config(asc: &[u8], scale: u32) -> io::Result<(u32, usize)> {
    const RATES: [u32; 13] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    if asc.len() < 2 || asc[0] >> 3 != 2 || asc[1] & 7 != 0 {
        return Err(invalid("unsupported AAC configuration"));
    }
    let index = (((asc[0] & 7) << 1) | (asc[1] >> 7)) as usize;
    let rate = *RATES
        .get(index)
        .ok_or_else(|| invalid("unsupported AAC sample rate"))?;
    let channels = ((asc[1] >> 3) & 15) as usize;
    if rate != scale || !(1..=2).contains(&channels) {
        return Err(invalid("AAC rate or channel mismatch"));
    }
    // The common sync extension advertises whether SBR is present. SBR/PS is not LC.
    let extension = &asc[2..];
    let padding = extension
        .strip_prefix(&[0x56, 0xe5, 0])
        .unwrap_or(extension);
    if padding.iter().any(|&byte| byte != 0) {
        return Err(invalid("unsupported AAC extension"));
    }
    Ok((rate, channels))
}

/// Like `config`, for containers that do not repeat the rate.
pub(crate) fn own_config(asc: &[u8]) -> io::Result<(u32, usize)> {
    if asc.len() < 2 || asc.len() > 32 {
        return Err(invalid("invalid AAC config"));
    }
    [
        48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ]
    .into_iter()
    .find_map(|hz| config(asc, hz).ok())
    .ok_or_else(|| invalid("unsupported AAC-LC config"))
}

const FRAME: u64 = 1024;
/// Bounds the silence a forged timestamp can request, about six hours at 48 kHz.
const MAX_SILENCE: u64 = 1_000_000 * FRAME;
/// Packet times may wander this far from the decoded sample count before a gap is filled.
const JITTER: u64 = FRAME / 2;

fn timing(audio: &Audio) -> io::Result<u64> {
    if audio.samples.is_empty() || audio.runs.is_empty() {
        return Err(invalid("empty AAC track"));
    }
    let mut count = 0u64;
    let mut duration = 0u64;
    for &(n, delta) in &audio.runs {
        if n == 0 || delta == 0 {
            return Err(invalid("invalid AAC timing"));
        }
        count = count
            .checked_add(u64::from(n))
            .ok_or_else(|| invalid("AAC timing overflow"))?;
        duration = duration
            .checked_add(u64::from(n) * u64::from(delta))
            .ok_or_else(|| invalid("AAC duration overflow"))?;
    }
    if count != audio.samples.len() as u64
        || u64::from(audio.priming) > duration
        || duration > count * FRAME + MAX_SILENCE
    {
        return Err(invalid("AAC timing mismatch"));
    }
    Ok(duration)
}

pub(super) fn decode(
    input: &mut (impl Read + Seek),
    audio: &Audio,
    output: impl Write,
) -> io::Result<()> {
    let asc = &audio.asc;
    let (rate, channels) = config(asc, audio.scale)?;
    let end = timing(audio)?;
    let mut params = CodecParameters::new();
    params
        .for_codec(CODEC_TYPE_AAC)
        .with_extra_data(asc.to_vec().into_boxed_slice());
    let mut decoder = AacDecoder::try_new(&params, &DecoderOptions::default())
        .map_err(|_| invalid("invalid AAC configuration"))?;
    let mut resampler = super::resample::Resampler::new(output, rate)?;
    let deltas = audio
        .runs
        .iter()
        .flat_map(|&(n, delta)| std::iter::repeat_n(u64::from(delta), n as usize));
    let priming = u64::from(audio.priming);
    let silence = |from: u64, to: u64, resampler: &mut super::resample::Resampler<_>| {
        const BLOCK: [[f32; 2]; FRAME as usize] = [[0.; 2]; FRAME as usize];
        let mut left = to.saturating_sub(from.max(priming));
        while left > 0 {
            let n = left.min(FRAME);
            resampler.push(&BLOCK[..n as usize])?;
            left -= n;
        }
        Ok::<_, io::Error>(())
    };
    // Samples rendered so far, and the time the container gives the next packet.
    let (mut start, mut stamp) = (0u64, 0u64);
    for (&(offset, size), delta) in audio.samples.iter().zip(deltas) {
        if size == 0 || size > 16 * 1024 * 1024 || offset.checked_add(u64::from(size)).is_none() {
            return Err(invalid("invalid AAC packet size or offset"));
        }
        input.seek(SeekFrom::Start(offset))?;
        let mut bytes = vec![0; size as usize];
        input.read_exact(&mut bytes)?;
        if stamp > start + JITTER {
            silence(start, stamp, &mut resampler)?;
            start = stamp;
        }
        stamp += delta;
        let packet = Packet::new_from_boxed_slice(0, start, 1024, bytes.into_boxed_slice());
        let decoded = decoder
            .decode(&packet)
            .map_err(|_| invalid("invalid AAC packet"))?;
        let buf = match decoded {
            AudioBufferRef::F32(buf) => buf,
            _ => return Err(invalid("unexpected AAC sample format")),
        };
        if buf.spec().rate != rate
            || buf.spec().channels.count() != channels
            || buf.frames() != 1024
        {
            return Err(invalid("unexpected decoded AAC frame"));
        }
        let from = priming.saturating_sub(start).min(FRAME) as usize;
        let to = end.saturating_sub(start).min(1024) as usize;
        if from < to {
            let left = buf.chan(0);
            let frames: Vec<[f32; 2]> = if channels == 1 {
                left[from..to]
                    .iter()
                    .map(|&v| {
                        let value = v * std::f32::consts::FRAC_1_SQRT_2;
                        [value, value]
                    })
                    .collect()
            } else {
                let right = buf.chan(1);
                (from..to).map(|i| [left[i], right[i]]).collect()
            };
            resampler.push(&frames)?;
        }
        start += FRAME;
    }
    if end > start + JITTER {
        silence(start, end, &mut resampler)?;
    }
    resampler.finish()
}

#[cfg(test)]
mod tests {
    use super::{config, decode, timing};
    use crate::mp4::Audio;
    use std::io::Cursor;

    fn audio(runs: Vec<(u32, u32)>, count: usize, priming: u32) -> Audio {
        Audio {
            entry: vec![],
            asc: vec![],
            samples: vec![(0, 1); count],
            runs,
            scale: 44100,
            priming,
        }
    }

    #[test]
    fn accepts_only_supported_asc() {
        assert_eq!(config(&[0x12, 0x10], 44100).unwrap(), (44100, 2));
        assert_eq!(config(&[0x12, 0x08], 44100).unwrap(), (44100, 1));
        assert!(config(&[0x12], 44100).is_err());
        assert!(config(&[0x0a, 0x10], 44100).is_err());
        assert!(config(&[0x12, 0x18], 44100).is_err());
        assert!(config(&[0x12, 0x10], 48000).is_err());
        assert!(config(&[0x12, 0x14], 44100).is_err());
        assert!(config(&[0x12, 0x10, 0x56, 0xe5, 0x00], 44100).is_ok());
        assert!(config(&[0x12, 0x10, 0x56, 0xe5, 0x80], 44100).is_err());
    }

    #[test]
    fn validates_timing_and_priming() {
        assert_eq!(
            timing(&audio(vec![(2, 1024), (1, 300)], 3, 1024)).unwrap(),
            2348
        );
        assert_eq!(
            timing(&audio(vec![(1, 3200), (1, 1023)], 2, 0)).unwrap(),
            4223
        );
        assert!(timing(&audio(vec![(1, u32::MAX)], 1, 0)).is_err());
        assert!(timing(&audio(vec![(1, 1024)], 2, 0)).is_err());
        assert!(timing(&audio(vec![(1, 20)], 1, 21)).is_err());
        assert!(timing(&audio(vec![(0, 1024)], 1, 0)).is_err());
    }

    #[test]
    fn decodes_all_packets_and_trims_priming_and_tail() {
        let mut track = audio(vec![(1, 1024), (1, 300)], 2, 1100);
        track.scale = 48000;
        track.asc = vec![0x11, 0x90];
        track.samples = vec![(0, 1), (1, 1)];
        let mut output = Vec::new();
        decode(&mut Cursor::new([0xe0, 0xe0]), &track, &mut output).unwrap();
        assert_eq!(output.len(), 224 * 4);
        assert!(output.iter().all(|&b| b == 0));

        track.priming = 1324;
        assert!(decode(&mut Cursor::new([0xe0, 0x00]), &track, Vec::new()).is_err());
    }
}
