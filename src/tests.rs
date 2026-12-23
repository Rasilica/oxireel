use std::io::Cursor;
const HEADER: &[u8] = b"RIFF(\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x40\x1f\0\0\0\x7d\0\0\x04\0\x10\0data\x04\0\0\0abcd";

#[test]
fn counts_interleaved_frames() {
    let info = super::probe(Cursor::new(HEADER)).unwrap();
    assert_eq!((info.channels, info.frames, info.duration_ms()), (2, 1, 0));
}

#[test]
fn rejects_corrupt_or_unsupported_headers() {
    for index in [0, 4, 8, 12, 16, 20, 22, 24, 28, 32, 34, 36, 40] {
        let mut data = HEADER.to_vec();
        data[index] ^= 1;
        assert!(super::probe(Cursor::new(data)).is_err(), "offset {index}");
    }
    for end in 0..HEADER.len() {
        assert!(super::probe(Cursor::new(&HEADER[..end])).is_err());
    }
}

fn wav(rate: u32, channels: u16, samples: &[i16], padded_metadata: bool) -> Vec<u8> {
    let data_size = (samples.len() * 2) as u32;
    let metadata_size = if padded_metadata { 10 } else { 0 };
    let block = channels * 2;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + metadata_size + data_size).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    if padded_metadata {
        wav.extend_from_slice(b"JUNK\x01\0\0\0x\0");
    }
    wav.extend_from_slice(b"fmt \x10\0\0\0\x01\0");
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
    wav.extend_from_slice(&block.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_size.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

#[test]
fn trims_stereo_frames_and_omits_padded_metadata() {
    let samples = [10, -10, 20, -20, 30, -30, 40, -40];
    let input = wav(1000, 2, &samples, true);
    let mut output = Vec::new();
    super::trim(Cursor::new(input), &mut output, 1, 3).unwrap();
    assert_eq!(output, wav(1000, 2, &samples[2..6], false));
}

#[test]
fn floors_fractional_frame_boundaries() {
    let samples = [1, 2, 3, 4, 5, 6];
    let input = wav(1500, 1, &samples, false);
    let mut output = Vec::new();
    super::trim(Cursor::new(input), &mut output, 1, 3).unwrap();
    assert_eq!(output, wav(1500, 1, &samples[1..4], false));
}

#[test]
fn rejects_invalid_ranges_and_overflow_before_writing() {
    let input = wav(1000, 1, &[1, 2, 3, 4], false);
    for (start, end) in [(0, 0), (3, 2), (0, 5), (4, 5), (0, u64::MAX)] {
        let mut output = Vec::new();
        assert!(super::trim(Cursor::new(&input), &mut output, start, end).is_err());
        assert!(output.is_empty());
    }
    let mut output = Vec::new();
    assert!(super::trim(Cursor::new(wav(100, 1, &[1, 2], false)), &mut output, 1, 2).is_err());
    assert!(output.is_empty());
}

#[test]
fn rejects_short_audio_copy() {
    use std::io::{self, Read, Seek, SeekFrom};

    struct ShortAudio(Cursor<Vec<u8>>);
    impl Read for ShortAudio {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0.position() >= 46 {
                return Ok(0);
            }
            let available = (46 - self.0.position()) as usize;
            let count = buf.len().min(available);
            self.0.read(&mut buf[..count])
        }
    }
    impl Seek for ShortAudio {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.0.seek(pos)
        }
    }
    let input = ShortAudio(Cursor::new(wav(1000, 1, &[1, 2, 3, 4], false)));
    let err = super::trim(input, Vec::new(), 0, 4).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
}
