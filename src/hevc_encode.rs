//! AVC MP4 to raw HEVC Annex B, re-encoded frame by frame at a fixed QP.
use nanocodec::hevc::HevcBackend;
use nanocodec::{Codec, Encoder, EncoderConfig, FrameRate, ParamOverrides, RawFrame, StreamSignal};
use std::io::{self, Read, Seek, Write};

/// Largest HEVC quantiser parameter for 8-bit video.
const MAX_QP: u8 = 51;
/// Frames between key pictures.
pub(crate) const KEY_INTERVAL: u32 = 30;
/// 64x64 CTB, the block size the nanocodec HEVC backend's own tests use.
const BLOCK_LOG2: u8 = 6;
#[cfg(test)]
const NOMINAL_RATE: FrameRate = FrameRate { num: 30, den: 1 };

fn error(kind: io::ErrorKind, message: impl ToString) -> io::Error {
    io::Error::new(kind, message.to_string())
}

/// Decode an AVC track and write it as a raw HEVC Annex B stream.
///
/// Memory stays bounded: each decoded frame is encoded and written before the next one is decoded.
pub fn encode(mut input: impl Read + Seek, mut output: impl Write, qp: u8) -> io::Result<()> {
    if qp > MAX_QP {
        return Err(error(
            io::ErrorKind::InvalidInput,
            format!("qp {qp} outside 0..={MAX_QP}"),
        ));
    }
    let (track, rate, expected, _) = crate::mp4::demux::native::inspect(&mut input)?;
    let fps = FrameRate {
        num: rate.num,
        den: rate.den,
    };
    let mut count = 0u64;
    let mut encoder = None;
    crate::decode::decode_frames(input, track, |w, h, frame| {
        write_frame(&mut encoder, &mut output, qp, w, h, frame, fps)?;
        count += 1;
        Ok(())
    })?;
    if count == 0 || count != u64::from(expected) {
        return Err(error(
            io::ErrorKind::InvalidData,
            "unexpected HEVC frame count",
        ));
    }
    output.flush()
}

// The encoder is created on the first frame because only then are the dimensions known.
pub(crate) fn write_frame(
    encoder: &mut Option<Encoder<HevcBackend>>,
    output: &mut impl Write,
    qp: u8,
    width: usize,
    height: usize,
    frame: &[u8],
    fps: FrameRate,
) -> io::Result<()> {
    if encoder.is_none() {
        *encoder = Some(new_encoder(
            width,
            height,
            fps,
            qp,
            ParamOverrides::default(),
            KEY_INTERVAL,
        )?);
    }
    let raw = RawFrame::packed_i420(frame, width, height)
        .map_err(|e| error(io::ErrorKind::InvalidData, e))?;
    let coded = encoder
        .as_mut()
        .unwrap()
        .encode_raw(&raw)
        .map_err(|e| error(io::ErrorKind::InvalidData, e))?;
    if coded.data.is_empty() {
        return Err(error(
            io::ErrorKind::InvalidData,
            "missing HEVC access unit",
        ));
    }
    output.write_all(&coded.data)
}
pub(crate) fn new_encoder(
    width: usize,
    height: usize,
    fps: FrameRate,
    qp: u8,
    params: ParamOverrides,
    intra_period: u32,
) -> io::Result<Encoder<HevcBackend>> {
    let config = encoder_config(width, height, fps, qp, params, intra_period);
    Encoder::<HevcBackend>::new(config).map_err(|e| error(io::ErrorKind::InvalidInput, e))
}

pub(crate) fn encoder_config(
    width: usize,
    height: usize,
    fps: FrameRate,
    qp: u8,
    params: ParamOverrides,
    intra_period: u32,
) -> EncoderConfig {
    EncoderConfig {
        codec: Codec::Hevc,
        width,
        height,
        frame_rate: fps,
        quantizer: u32::from(qp),
        intra_period,
        block_log2: BLOCK_LOG2,
        temporal_layers: 1,
        key_qp_offset: None,
        signal: StreamSignal {
            timing: nanocodec::encoder::TimingSignal::Constant,
            ..Default::default()
        },
        params,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nanocodec::hevc::Decoder;
    use std::io::Cursor;

    fn gradient(width: usize, height: usize, shift: usize) -> Vec<u8> {
        let mut frame = vec![128u8; width * height * 3 / 2];
        for (i, sample) in frame[..width * height].iter_mut().enumerate() {
            *sample = (16 + (i % width + i / width + shift) % 220) as u8;
        }
        frame
    }

    // Every frame must come out as a decodable access unit of the original size.
    fn assert_round_trip(width: usize, height: usize, qp: u8) {
        let mut encoder = None;
        let mut decoder = Decoder::new();
        for index in 0..3 {
            let mut unit = Vec::new();
            let frame = gradient(width, height, index * 2);
            write_frame(
                &mut encoder,
                &mut unit,
                qp,
                width,
                height,
                &frame,
                NOMINAL_RATE,
            )
            .unwrap();
            assert!(!unit.is_empty(), "frame {index} produced no data");
            let picture = decoder.decode(&unit).unwrap();
            assert_eq!((picture.width(), picture.height()), (width, height));
        }
    }

    #[test]
    fn rejects_qp_above_51_before_reading_input() {
        let mut out = Vec::new();
        let err = encode(Cursor::new(Vec::new()), &mut out, 52).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(out.is_empty());
    }

    #[test]
    fn encodes_64x64_at_boundary_qps() {
        assert_round_trip(64, 64, 0);
        assert_round_trip(64, 64, MAX_QP);
    }

    #[test]
    fn encodes_320x180_which_is_not_a_multiple_of_the_minimum_block() {
        assert_round_trip(320, 180, 28);
    }

    #[test]
    fn output_starts_with_annex_b_start_code() {
        let mut unit = Vec::new();
        write_frame(
            &mut None,
            &mut unit,
            30,
            64,
            64,
            &gradient(64, 64, 0),
            NOMINAL_RATE,
        )
        .unwrap();
        assert!(unit.starts_with(&[0, 0, 0, 1]) || unit.starts_with(&[0, 0, 1]));
    }

    #[test]
    fn rejects_odd_dimensions() {
        let frame = vec![0; 63 * 64 * 2];
        let err =
            write_frame(&mut None, &mut Vec::new(), 30, 63, 64, &frame, NOMINAL_RATE).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn rejects_truncated_frame() {
        let err = write_frame(
            &mut None,
            &mut Vec::new(),
            30,
            64,
            64,
            &[0; 100],
            NOMINAL_RATE,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn invalid_container_is_an_error() {
        assert!(encode(Cursor::new(Vec::new()), Vec::new(), 30).is_err());
    }
}
