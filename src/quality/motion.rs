//! Compare complete independent GOPs. Never splice predictive frames across encoders.
use super::{codec_error, score};
use crate::mp4::mux::Muxer;
use nanocodec::{Codec, Encoder, EncoderConfig, RawFrame, h264::H264Backend, hevc::HevcBackend};
use std::{
    io::{self, Seek, Write},
    sync::Arc,
};

mod adaptive;
pub(super) use adaptive::Adaptive;
mod worker;
use worker::Worker;

const MAX_BUFFERED: usize = 32 * 1024 * 1024;
type Avc = Encoder<H264Backend>;
type FrameResult = (Vec<u8>, u64);

enum MotionEncoder {
    Avc(Box<Avc>),
    Hevc(Box<Encoder<HevcBackend>>),
}

impl MotionEncoder {
    fn new(config: EncoderConfig, hevc: bool) -> io::Result<Self> {
        if hevc {
            Ok(Self::Hevc(Box::new(
                Encoder::<HevcBackend>::new(config).map_err(codec_error)?,
            )))
        } else {
            Ok(Self::Avc(Box::new(Avc::new(config).map_err(codec_error)?)))
        }
    }

    fn encode(&mut self, data: &[u8]) -> io::Result<Vec<u8>> {
        match self {
            Self::Avc(encoder) => encode_frame(encoder, data),
            Self::Hevc(encoder) => {
                let packet = encode_frame(encoder, data)?;
                if packet.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "missing HEVC access unit",
                    ));
                }
                Ok(packet)
            }
        }
    }

    fn evaluate(&mut self, data: &[u8]) -> io::Result<FrameResult> {
        let packet = self.encode(data)?;
        let error = match self {
            Self::Avc(encoder) => score::squared_error(encoder.reconstruction(), data)?,
            Self::Hevc(encoder) => score::squared_error(encoder.reconstruction(), data)?,
        };
        Ok((packet, error))
    }
}

fn encode_frame<B: nanocodec::CodecBackend>(
    encoder: &mut Encoder<B>,
    data: &[u8],
) -> io::Result<Vec<u8>> {
    let config = encoder.config();
    let raw = RawFrame::packed_i420(data, config.width, config.height).map_err(codec_error)?;
    Ok(encoder.encode_raw(&raw).map_err(codec_error)?.data)
}

#[derive(Default)]
struct Trial {
    packets: Vec<Vec<u8>>,
    bytes: usize,
    error: u64,
}

impl Trial {
    fn record(&mut self, (packet, error): FrameResult) {
        self.bytes += packet.len();
        self.packets.push(packet);
        self.error += error;
    }

    fn flush(&mut self, mux: &mut Muxer<impl Write + Seek>, hevc: bool) -> io::Result<()> {
        for packet in self.packets.drain(..) {
            if hevc {
                mux.push_hevc(&packet)?;
            } else {
                mux.push(&packet)?;
            }
        }
        Ok(())
    }
}

pub(super) struct Search {
    local: Vec<MotionEncoder>,
    workers: Vec<Worker>,
    trials: Vec<Trial>,
    limit: usize,
    hevc: bool,
    pending: bool,
}

impl Search {
    pub(super) fn new(config: EncoderConfig, threads: usize) -> io::Result<Self> {
        let mut configs = vec![config.clone()];
        // Widen motion search and price 4x4 vs 8x8 luma residuals, retaining
        // the baseline reference structure so MP4 parameter sets stay stable.
        let mut params = nanocodec::preset_params(Codec::H264, 1, "slow").map_err(codec_error)?;
        params.set("h264.transform_size_rd", 1.0);
        params.set("h264.residual_rd_lambda", 0.315);
        for step in [1, 3] {
            let quantizer = (config.quantizer + step).min(51);
            configs.push(EncoderConfig {
                quantizer,
                params: params.clone(),
                ..config.clone()
            });
            if quantizer == 51 {
                break;
            }
        }
        Self::from_configs(configs, threads, false)
    }

    // Parameter overrides must preserve identical VPS/SPS/PPS across candidates.
    // `last` must only mark a 30-frame boundary or the end of the stream.
    pub(super) fn hevc(configs: Vec<EncoderConfig>, threads: usize) -> io::Result<Self> {
        let valid = configs.first().is_some_and(|first| {
            configs.len() <= 3
                && first.codec == Codec::Hevc
                && first.intra_period == crate::hevc_encode::KEY_INTERVAL
                && configs.iter().all(|c| {
                    c.codec == Codec::Hevc
                        && c.width == first.width
                        && c.height == first.height
                        && c.frame_rate.num == first.frame_rate.num
                        && c.frame_rate.den == first.frame_rate.den
                        && c.intra_period == first.intra_period
                        && c.block_log2 == first.block_log2
                        && c.temporal_layers == first.temporal_layers
                        && c.key_qp_offset == first.key_qp_offset
                        && c.quantizer == first.quantizer
                        && c.signal == first.signal
                })
        });
        if !valid {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected 1..=3 matching HEVC configurations with a 30-frame intra period",
            ));
        }
        Self::from_configs(configs, threads, true)
    }

    fn from_configs(
        mut configs: Vec<EncoderConfig>,
        threads: usize,
        hevc: bool,
    ) -> io::Result<Self> {
        let trials = configs.iter().map(|_| Trial::default()).collect();
        // The caller owns the baseline and any candidates without a worker.
        let split = configs.len() + 1 - threads.max(1).min(configs.len());
        let workers = configs
            .drain(split..)
            .map(|c| Worker::with_codec(c, hevc))
            .collect::<io::Result<_>>()?;
        let local = configs
            .into_iter()
            .map(|c| MotionEncoder::new(c, hevc))
            .collect::<io::Result<_>>()?;
        Ok(Self {
            local,
            workers,
            trials,
            limit: MAX_BUFFERED,
            hevc,
            pending: false,
        })
    }

    pub(super) fn push(
        &mut self,
        data: Vec<u8>,
        last: bool,
        mux: &mut Muxer<impl Write + Seek>,
    ) -> io::Result<()> {
        if self.trials.len() == 1 {
            let packet = self.local[0].encode(&data)?;
            return if self.hevc {
                mux.push_hevc(&packet)
            } else {
                mux.push(&packet)
            };
        }
        let frame = Arc::new(data);
        for worker in &mut self.workers {
            worker.send(&frame)?;
        }
        // Keep the slower HEVC candidates busy while decoding the next
        // frame. Retire the previous replies before recording this frame.
        if self.pending {
            self.receive_workers()?;
            self.pending = false;
            if self.over_budget() {
                self.fallback_to_baseline(mux)?;
                return mux.push_hevc(&self.local[0].encode(&frame)?);
            }
        }
        for (trial, encoder) in self.trials.iter_mut().zip(&mut self.local) {
            trial.record(encoder.evaluate(&frame)?);
        }
        // Local packets alone can already force fallback. Don't start
        // another frame speculatively in that case or at a GOP boundary.
        if self.hevc && !last && !self.workers.is_empty() && !self.over_budget() {
            self.pending = true;
            return Ok(());
        }
        self.receive_workers()?;
        if self.over_budget() {
            return self.fallback_to_baseline(mux);
        }
        if last {
            let scores: Vec<_> = self.trials.iter().map(|t| (t.bytes, t.error)).collect();
            self.trials[score::best(&scores)].flush(mux, self.hevc)?;
            self.trials.fill_with(Trial::default);
        }
        Ok(())
    }

    fn receive_workers(&mut self) -> io::Result<()> {
        let (_, remote) = self.trials.split_at_mut(self.local.len());
        for (trial, worker) in remote.iter_mut().zip(&mut self.workers) {
            trial.record(worker.receive()?);
        }
        Ok(())
    }

    fn over_budget(&self) -> bool {
        self.trials.iter().map(|trial| trial.bytes).sum::<usize>() > self.limit
    }

    fn fallback_to_baseline(&mut self, mux: &mut Muxer<impl Write + Seek>) -> io::Result<()> {
        self.workers.clear();
        self.pending = false;
        self.local.truncate(1);
        self.trials.truncate(1);
        self.trials[0].flush(mux, self.hevc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quality::Adaptive;
    use nanocodec::FrameRate;
    use std::io::Cursor;

    fn config() -> EncoderConfig {
        let fps = FrameRate { num: 25, den: 1 };
        Adaptive::default()
            .prepare(23, (64, 64), fps, 25, 0, &[90; 64 * 64])
            .unwrap()
    }

    #[test]
    fn hevc_overlaps_one_worker_frame_and_drains_the_final_group() {
        let fps = FrameRate { num: 25, den: 1 };
        let mut search =
            Search::hevc(crate::quality::hevc_candidates(64, 64, fps, 28).unwrap(), 3).unwrap();
        let mut mux = Muxer::new_hevc(
            Cursor::new(Vec::new()),
            64,
            64,
            crate::mp4::Rate { num: 25, den: 1 },
        )
        .unwrap();
        let data = vec![97; 64 * 64 * 3 / 2];
        for index in 0..3 {
            search.push(data.clone(), false, &mut mux).unwrap();
            assert_eq!(search.trials[0].packets.len(), index + 1);
            for trial in &search.trials[1..] {
                assert_eq!(
                    trial.packets.len(),
                    index,
                    "expected one pending worker reply"
                );
            }
        }
        search.push(data, true, &mut mux).unwrap();
        assert!(search.trials.iter().all(|trial| trial.packets.is_empty()));
        mux.finish().unwrap();
    }

    #[test]
    fn local_budget_overflow_stops_before_dispatching_another_frame() {
        let fps = FrameRate { num: 25, den: 1 };
        let mut search =
            Search::hevc(crate::quality::hevc_candidates(64, 64, fps, 28).unwrap(), 3).unwrap();
        let mut mux = Muxer::new_hevc(Cursor::new(Vec::new()), 64, 64, 25u32.into()).unwrap();
        search.limit = 1;
        search
            .push(vec![90; 64 * 64 * 3 / 2], false, &mut mux)
            .unwrap();
        assert!(search.workers.is_empty());
        assert!(!search.pending);
        mux.finish().unwrap();
    }

    #[test]
    fn hevc_groups_reset_and_budget_streams_baseline() {
        let config = crate::hevc_encode::new_encoder(
            64,
            64,
            FrameRate { num: 25, den: 1 },
            23,
            nanocodec::ParamOverrides::default(),
            30,
        )
        .unwrap()
        .config()
        .clone();
        let mut baseline =
            nanocodec::Encoder::<nanocodec::hevc::HevcBackend>::new(config.clone()).unwrap();
        let mut search = Search::hevc(vec![config.clone(), config], 2).unwrap();
        let mut expected = Cursor::new(Vec::new());
        let mut actual = Cursor::new(Vec::new());
        let mut reference =
            Muxer::new_hevc(&mut expected, 64, 64, crate::mp4::Rate { num: 25, den: 1 }).unwrap();
        let mut output =
            Muxer::new_hevc(&mut actual, 64, 64, crate::mp4::Rate { num: 25, den: 1 }).unwrap();
        for i in 0..65 {
            let data = vec![90 + (i % 3) as u8; 64 * 64 * 3 / 2];
            let raw = RawFrame::packed_i420(&data, 64, 64).unwrap();
            reference
                .push_hevc(&baseline.encode_raw(&raw).unwrap().data)
                .unwrap();
            if i == 61 {
                search.limit = 1;
            }
            search
                .push(data, i == 29 || i == 59 || i == 64, &mut output)
                .unwrap();
            if i == 29 || i == 59 {
                assert!(
                    search
                        .trials
                        .iter()
                        .all(|t| t.packets.is_empty() && t.bytes == 0 && t.error == 0)
                );
                assert_eq!(search.trials.len(), 2);
            }
        }
        assert_eq!(search.trials.len(), 1);
        assert!(search.workers.is_empty());
        reference.finish().unwrap();
        output.finish().unwrap();
        assert_eq!(actual.into_inner(), expected.into_inner());
    }

    #[test]
    fn hevc_rejects_empty_and_mismatched_configs() {
        assert!(Search::hevc(vec![], 1).is_err());
        let config = crate::hevc_encode::new_encoder(
            64,
            64,
            FrameRate { num: 25, den: 1 },
            23,
            nanocodec::ParamOverrides::default(),
            30,
        )
        .unwrap()
        .config()
        .clone();
        assert!(Search::hevc(vec![config.clone(); 4], 2).is_err());
        let mut other = config.clone();
        other.width = 128;
        assert!(Search::hevc(vec![config.clone(), other], 2).is_err());
        let mut other = config.clone();
        other.quantizer += 1;
        assert!(Search::hevc(vec![config, other], 2).is_err());
    }

    #[test]
    fn worker_returns_encoding_error() {
        let mut worker = Worker::new(config()).unwrap();
        worker.send(&Arc::new(vec![0; 8])).unwrap();
        assert!(worker.receive().is_err());
    }

    #[test]
    fn shutdown_releases_an_unread_frame() {
        // A different candidate may fail after a frame was dispatched.
        let frame = Arc::new(vec![90; 64 * 64 * 3 / 2]);
        let mut worker = Worker::new(config()).unwrap();
        worker.send(&frame).unwrap();
        drop(worker);
        assert_eq!(Arc::strong_count(&frame), 1);
    }

    #[test]
    fn shutdown_releases_two_unread_hevc_frames() {
        let config = crate::hevc_encode::new_encoder(
            64,
            64,
            FrameRate { num: 25, den: 1 },
            23,
            nanocodec::ParamOverrides::default(),
            30,
        )
        .unwrap()
        .config()
        .clone();
        let frame = Arc::new(vec![90; 64 * 64 * 3 / 2]);
        let mut worker = Worker::with_codec(config, true).unwrap();
        worker.send(&frame).unwrap();
        worker.send(&frame).unwrap();
        drop(worker);
        assert_eq!(Arc::strong_count(&frame), 1);
    }

    #[test]
    fn budget_exhaustion_keeps_complete_baseline() {
        let data = vec![90; 64 * 64 * 3 / 2];
        let raw = RawFrame::packed_i420(&data, 64, 64).unwrap();
        let mut baseline = Avc::new(config()).unwrap();
        let mut search = Search::new(config(), 3).unwrap();
        assert_eq!(search.workers.len(), 2);
        let mut expected = Cursor::new(Vec::new());
        let mut actual = Cursor::new(Vec::new());
        let mut reference = Muxer::new(&mut expected, 64, 64, 25u32).unwrap();
        let mut output = Muxer::new(&mut actual, 64, 64, 25u32).unwrap();
        for i in 0..4 {
            if i == 1 {
                search.limit = 1;
            }
            reference
                .push(&baseline.encode_raw(&raw).unwrap().data)
                .unwrap();
            search.push(data.clone(), i == 3, &mut output).unwrap();
        }
        assert!(search.workers.is_empty());
        assert_eq!(search.trials.len(), 1);
        reference.finish().unwrap();
        output.finish().unwrap();
        assert_eq!(actual.into_inner(), expected.into_inner());
    }
}
