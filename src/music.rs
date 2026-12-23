use std::{
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use symphonia::core::{
    audio::SampleBuffer,
    codecs::{CODEC_TYPE_NULL, Decoder, DecoderOptions},
    errors::Error as AudioError,
    formats::{FormatOptions, FormatReader},
    io::MediaSourceStream,
    meta::MetadataOptions,
    probe::Hint,
};

fn invalid(message: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

fn audio_error(error: AudioError) -> io::Error {
    match error {
        AudioError::IoError(error) => error,
        other => invalid(other),
    }
}

struct Input {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track: u32,
    rate: Option<u32>,
    samples: Vec<i16>,
    pos: usize,
    done: bool,
}

impl Input {
    fn open(path: &Path) -> io::Result<Self> {
        let source = MediaSourceStream::new(Box::new(File::open(path)?), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|ext| ext.to_str()) {
            hint.with_extension(ext);
        }
        let format = symphonia::default::get_probe()
            .format(
                &hint,
                source,
                &FormatOptions {
                    enable_gapless: true,
                    ..Default::default()
                },
                &MetadataOptions::default(),
            )
            .map_err(audio_error)?
            .format;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or_else(|| invalid("no audio track"))?;
        let decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())
            .map_err(audio_error)?;
        let id = track.id;
        let rate = track.codec_params.sample_rate;
        let mut input = Self {
            format,
            decoder,
            track: id,
            rate,
            samples: Vec::new(),
            pos: 0,
            done: false,
        };
        input.fill()?;
        if input.rate.is_none() {
            return Err(invalid("missing sample rate"));
        }
        Ok(input)
    }

    fn fill(&mut self) -> io::Result<()> {
        while self.pos == self.samples.len() && !self.done {
            let packet = match self.format.next_packet() {
                Ok(packet) => packet,
                Err(AudioError::IoError(error)) if error.kind() == io::ErrorKind::UnexpectedEof => {
                    self.done = true;
                    break;
                }
                Err(error) => return Err(audio_error(error)),
            };
            if packet.track_id() != self.track {
                continue;
            }
            let decoded = self.decoder.decode(&packet).map_err(audio_error)?;
            let spec = *decoded.spec();
            let channels = spec.channels.count();
            if !(1..=2).contains(&channels) {
                return Err(invalid("only mono or stereo input is supported"));
            }
            if spec.rate == 0 || self.rate.is_some_and(|rate| rate != spec.rate) {
                return Err(invalid("sample rate changed or invalid"));
            }
            self.rate = Some(spec.rate);
            let mut samples = SampleBuffer::<i16>::new(decoded.capacity() as u64, spec);
            samples.copy_interleaved_ref(decoded);
            self.samples.clear();
            self.pos = 0;
            for frame in samples.samples().chunks_exact(channels) {
                self.samples.push(frame[0]);
                self.samples
                    .push(if channels == 1 { frame[0] } else { frame[1] });
            }
        }
        Ok(())
    }

    fn frame(&mut self) -> io::Result<Option<[i16; 2]>> {
        self.fill()?;
        if self.pos == self.samples.len() {
            return Ok(None);
        }
        let frame = [self.samples[self.pos], self.samples[self.pos + 1]];
        self.pos += 2;
        Ok(Some(frame))
    }
}

/// Mix one or two MP3, FLAC or WAV files into PCM16 stereo WAV.
/// Shorter inputs are padded with silence, and all inputs must have the same sample rate.
pub fn mix(inputs: &[PathBuf], mut output: impl Write + Seek) -> io::Result<()> {
    if !(1..=2).contains(&inputs.len()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected one or two inputs",
        ));
    }
    let mut sources = inputs
        .iter()
        .map(|path| Input::open(path))
        .collect::<io::Result<Vec<_>>>()?;
    let rate = sources[0]
        .rate
        .ok_or_else(|| invalid("missing sample rate"))?;
    if rate == 0 || sources.iter().any(|source| source.rate != Some(rate)) {
        return Err(invalid("input sample rates differ or are invalid"));
    }
    let byte_rate = rate
        .checked_mul(4)
        .ok_or_else(|| invalid("sample rate too large"))?;
    let start = output.stream_position()?;
    let mut header = [0u8; 44];
    header[..4].copy_from_slice(b"RIFF");
    header[8..16].copy_from_slice(b"WAVEfmt ");
    header[16..20].copy_from_slice(&16u32.to_le_bytes());
    header[20..22].copy_from_slice(&1u16.to_le_bytes());
    header[22..24].copy_from_slice(&2u16.to_le_bytes());
    header[24..28].copy_from_slice(&rate.to_le_bytes());
    header[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    header[32..34].copy_from_slice(&4u16.to_le_bytes());
    header[34..36].copy_from_slice(&16u16.to_le_bytes());
    header[36..40].copy_from_slice(b"data");
    output.write_all(&header)?;
    let mut bytes = Vec::with_capacity(16384);
    let mut data_len = 0u32;
    loop {
        let mut sum = [0i32; 2];
        let mut any = false;
        for source in &mut sources {
            if let Some(frame) = source.frame()? {
                any = true;
                sum[0] += i32::from(frame[0]);
                sum[1] += i32::from(frame[1]);
            }
        }
        if !any {
            break;
        }
        data_len = data_len
            .checked_add(4)
            .filter(|len| *len <= u32::MAX - 36)
            .ok_or_else(|| invalid("WAV exceeds RIFF size limit"))?;
        for value in sum {
            let average = value / sources.len() as i32;
            bytes.extend_from_slice(
                &(average.clamp(i16::MIN as i32, i16::MAX as i32) as i16).to_le_bytes(),
            );
        }
        if bytes.len() == 16384 {
            output.write_all(&bytes)?;
            bytes.clear();
        }
    }
    output.write_all(&bytes)?;
    let end = output.stream_position()?;
    header[4..8].copy_from_slice(&(36 + data_len).to_le_bytes());
    header[40..44].copy_from_slice(&data_len.to_le_bytes());
    output.seek(SeekFrom::Start(start))?;
    output.write_all(&header)?;
    output.seek(SeekFrom::Start(end))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::Cursor,
        sync::atomic::{AtomicUsize, Ordering},
    };

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    struct Fixture(PathBuf);
    impl Fixture {
        fn new(bytes: &[u8]) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ff-music-{}-{}.wav",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::write(&path, bytes).unwrap();
            Self(path)
        }
        fn wav(rate: u32, channels: u16, samples: &[i16]) -> Self {
            let len = (samples.len() * 2) as u32;
            let mut bytes = Vec::new();
            bytes.extend_from_slice(b"RIFF");
            bytes.extend_from_slice(&(36 + len).to_le_bytes());
            bytes.extend_from_slice(b"WAVEfmt ");
            bytes.extend_from_slice(&16u32.to_le_bytes());
            bytes.extend_from_slice(&1u16.to_le_bytes());
            bytes.extend_from_slice(&channels.to_le_bytes());
            bytes.extend_from_slice(&rate.to_le_bytes());
            bytes.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
            bytes.extend_from_slice(&(channels * 2).to_le_bytes());
            bytes.extend_from_slice(&16u16.to_le_bytes());
            bytes.extend_from_slice(b"data");
            bytes.extend_from_slice(&len.to_le_bytes());
            for sample in samples {
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
            Self::new(&bytes)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    #[test]
    fn mono_mix_averages_and_pads_silence() {
        let a = Fixture::wav(48000, 1, &[1000, 1000]);
        let b = Fixture::wav(48000, 1, &[-500]);
        let mut out = Cursor::new(Vec::new());
        mix(&[a.0.clone(), b.0.clone()], &mut out).unwrap();
        let data = out.into_inner();
        assert_eq!(&data[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(data[4..8].try_into().unwrap()), 44);
        assert_eq!(u16::from_le_bytes(data[22..24].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(data[24..28].try_into().unwrap()), 48000);
        assert_eq!(u32::from_le_bytes(data[40..44].try_into().unwrap()), 8);
        let samples: Vec<_> = data[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|x| i16::from_le_bytes([x[0], x[1]]))
            .collect();
        assert_eq!(samples, [250, 250, 500, 500]);
    }

    #[test]
    fn single_stereo_and_invalid_inputs() {
        let a = Fixture::wav(44100, 2, &[123, -456]);
        let b = Fixture::wav(48000, 1, &[1]);
        let invalid = Fixture::new(b"not audio");
        let mut out = Cursor::new(Vec::new());
        mix(std::slice::from_ref(&a.0), &mut out).unwrap();
        assert_eq!(&out.into_inner()[44..], &[123, 0, 56, 254]);
        assert!(mix(&[], Cursor::new(Vec::new())).is_err());
        assert!(mix(&[a.0.clone(), b.0.clone()], Cursor::new(Vec::new())).is_err());
        assert!(mix(std::slice::from_ref(&invalid.0), Cursor::new(Vec::new())).is_err());
        assert!(
            mix(
                &[a.0.clone(), b.0.clone(), invalid.0.clone()],
                Cursor::new(Vec::new())
            )
            .is_err()
        );
        let surround = Fixture::wav(44100, 3, &[1, 2, 3]);
        assert!(mix(std::slice::from_ref(&surround.0), Cursor::new(Vec::new())).is_err());
    }
}
