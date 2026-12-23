//! Concatenate native MP4 video tracks into one video-only MP4.
use std::io::{self, Error, ErrorKind, Read, Seek, Write};

use super::Session;

/// Re-encode two to 64 constant-rate AVC MP4s in order into a video-only MP4.
/// All videos must have the same frame rate and decoded dimensions. Inputs
/// containing audio are accepted only when `mute` is true. The output must be
/// an empty stream positioned at zero; errors can leave it partially written.
pub fn concat_native<R: Read + Seek>(
    inputs: &mut [R],
    output: impl Write + Seek,
    mute: bool,
) -> io::Result<()> {
    if !(2..=64).contains(&inputs.len()) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "expected 2 to 64 inputs",
        ));
    }

    let mut tracks = Vec::with_capacity(inputs.len());
    let mut rate = None;
    for input in inputs.iter_mut() {
        let (track, current_rate, _, audio) = crate::mp4::demux::native::inspect(input)?;
        if audio.is_some() && !mute {
            return Err(Error::new(ErrorKind::InvalidInput, "audio requires mute"));
        }
        if rate.is_some_and(|previous| previous != current_rate) {
            return Err(Error::new(ErrorKind::InvalidInput, "frame rates differ"));
        }
        rate = Some(current_rate);
        tracks.push(track);
    }
    let rate = rate.ok_or_else(|| Error::new(ErrorKind::InvalidInput, "missing input"))?;
    let mut output = Some(output);
    let mut session = None;
    let mut dimensions = None;
    for (input, track) in inputs.iter_mut().zip(tracks) {
        crate::decode::decode_frames(input, track, |width, height, frame| {
            if dimensions.is_some_and(|previous| previous != (width, height)) {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "video dimensions differ",
                ));
            }
            if session.is_none() {
                let width_u32 = u32::try_from(width)
                    .map_err(|_| Error::new(ErrorKind::InvalidData, "invalid width"))?;
                let height_u32 = u32::try_from(height)
                    .map_err(|_| Error::new(ErrorKind::InvalidData, "invalid height"))?;
                let out = output
                    .take()
                    .ok_or_else(|| Error::other("missing output"))?;
                session = Some(Session::new(out, width_u32, height_u32, rate)?);
                dimensions = Some((width, height));
            }
            session
                .as_mut()
                .ok_or_else(|| Error::other("missing encoder"))?
                .push_frame(frame, false)
        })?;
    }
    session
        .ok_or_else(|| Error::new(ErrorKind::UnexpectedEof, "no decoded frames"))?
        .finish()?
        .finish()
}

#[cfg(test)]
mod tests {
    use super::concat_native;
    use std::io::{self, Cursor};

    fn video(width: usize, height: usize, frames: usize, fps: u32, luma: u8) -> Cursor<Vec<u8>> {
        let mut raw = Vec::new();
        for _ in 0..frames {
            raw.extend(std::iter::repeat_n(luma, width * height));
            raw.extend(std::iter::repeat_n(128, width * height / 2));
        }
        let mut output = Cursor::new(Vec::new());
        super::super::encode(&raw[..], &mut output, width as u32, height as u32, fps).unwrap();
        output.set_position(0);
        output
    }

    fn video_with_audio() -> Cursor<Vec<u8>> {
        fn atom(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut data = ((body.len() + 8) as u32).to_be_bytes().to_vec();
            data.extend_from_slice(name);
            data.extend_from_slice(body);
            data
        }

        let mut decoder = vec![0x40, 0x15];
        decoder.extend_from_slice(&[0; 11]);
        decoder.extend_from_slice(&[5, 2, 0x12, 0x10]);
        let mut es = vec![0, 1, 0, 4, decoder.len() as u8];
        es.extend(decoder);
        let mut config = vec![0; 4];
        config.extend_from_slice(&[3, es.len() as u8]);
        config.extend(es);
        let mut entry = vec![0; 28];
        entry[6..8].copy_from_slice(&1u16.to_be_bytes());
        entry.extend(atom(b"esds", &config));
        let audio = crate::mp4::Audio {
            entry: atom(b"mp4a", &entry),
            asc: vec![],
            samples: vec![(0, 1), (1, 1)],
            runs: vec![(2, 1)],
            scale: 10,
            priming: 0,
        };
        let mut output = Cursor::new(Vec::new());
        let mut session = super::super::Session::new(&mut output, 16, 16, 10).unwrap();
        for _ in 0..2 {
            session.push_frame(&[128; 384], false).unwrap();
        }
        session
            .finish()
            .unwrap()
            .finish_audio(&mut Cursor::new(b"ab"), &audio)
            .unwrap();
        output.set_position(0);
        output
    }

    #[test]
    fn audio_requires_mute_and_is_not_written() {
        let mut inputs = [video_with_audio(), video(16, 16, 1, 10, 80)];
        let error = concat_native(&mut inputs, Cursor::new(Vec::new()), false).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        let mut output = Cursor::new(Vec::new());
        concat_native(&mut inputs, &mut output, true).unwrap();
        output.set_position(0);
        let info = crate::mp4::probe(output).unwrap();
        assert_eq!(info.tracks.len(), 1);
        assert_eq!(info.tracks[0].kind, "video");
        assert_eq!(info.duration_ms, 300);
    }

    #[test]
    fn concatenates_frames_in_input_order() {
        let mut inputs = [video(16, 16, 2, 10, 50), video(16, 16, 3, 10, 190)];
        let mut output = Cursor::new(Vec::new());
        concat_native(&mut inputs, &mut output, false).unwrap();
        output.set_position(0);
        let info = crate::mp4::probe(&mut output).unwrap();
        assert_eq!(info.tracks.len(), 1);
        assert_eq!(info.duration_ms, 500);
        let mut decoded = Vec::new();
        crate::decode::decode(&mut output, &mut decoded, 0).unwrap();
        let frames = decoded.as_chunks::<{ 16 * 16 * 3 / 2 }>().0;
        assert_eq!(frames.len(), 5);
        for (index, frame) in frames.iter().enumerate() {
            let expected = if index < 2 { 50 } else { 190 };
            assert!(frame[0].abs_diff(expected) <= 8, "frame {index}");
        }
    }

    #[test]
    fn rejects_different_rates_and_dimensions() {
        for second in [video(16, 16, 1, 20, 80), video(32, 16, 1, 10, 80)] {
            let mut inputs = [video(16, 16, 1, 10, 80), second];
            assert!(concat_native(&mut inputs, Cursor::new(Vec::new()), false).is_err());
        }
    }

    #[test]
    fn requires_two_to_sixty_four_inputs() {
        for count in [0, 1, 65] {
            let mut inputs: Vec<_> = (0..count).map(|_| Cursor::new(Vec::<u8>::new())).collect();
            let error = concat_native(&mut inputs, Cursor::new(Vec::new()), false).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
    }
}
