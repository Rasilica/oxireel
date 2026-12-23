//! One key-frame lookahead per closed GOP. The worker encodes frame n
//! while the caller decodes n+1. Only the caller writes to the MP4.
use super::{MotionEncoder, Worker};
use crate::{mp4::mux::Muxer, quality::preset_config};
use nanocodec::{EncoderConfig, FrameRate};
use std::{
    collections::VecDeque,
    io::{self, Seek, Write},
    sync::Arc,
};

mod lean;

mod pattern;
use pattern::MotionHint;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Preset {
    #[default]
    Adaptive,
    Efficient,
    Dense,
    Archive,
    Lean,
}

impl Adaptive {
    pub(crate) fn dense() -> Self {
        Self {
            preset: Preset::Dense,
            ..Self::default()
        }
    }

    pub(crate) fn dense_parallel() -> Self {
        Self {
            parallel: Some(Parallel::default()),
            ..Self::dense()
        }
    }

    pub(crate) fn archive() -> Self {
        Self {
            preset: Preset::Archive,
            ..Self::default()
        }
    }

    pub(crate) fn archive_parallel() -> Self {
        Self {
            parallel: Some(Parallel::default()),
            ..Self::archive()
        }
    }

    pub(crate) fn lean(parallel: bool) -> Self {
        Self {
            preset: Preset::Lean,
            parallel: parallel.then(Parallel::default),
            ..Self::default()
        }
    }

    pub(crate) fn efficient() -> Self {
        Self {
            preset: Preset::Efficient,
            ..Self::default()
        }
    }
}

impl Preset {
    fn config(
        self,
        (w, h): (usize, usize),
        fps: FrameRate,
        qp: u8,
        hint: MotionHint,
    ) -> io::Result<EncoderConfig> {
        let preset = if self == Self::Archive {
            "veryslow"
        } else {
            "slow"
        };
        let mut config = preset_config(w, h, fps, qp, preset)?;
        // Keep the scaling list and chroma offsets stable across GOPs.
        config.key_qp_offset = Some(hint.discount);
        config.params.set("hevc.scaling_list", 0.0);
        config.params.set("hevc.chroma_qp_offset", 0.0);
        if self != Self::Archive {
            // Skip coarse walks on quiet blocks.
            config.params.set("analysis.predict_trigger", 1.0);
            config.params.set("analysis.predict_floor_per_sample", 2.0);
        }
        if matches!(self, Self::Dense | Self::Lean | Self::Efficient) {
            config.params.set("decision.winner_walk_keeps_skip", 0.0);
            // Recompute sample adaptive offsets on every picture and row.
            config.params.set("hevc.sao_stats_row_step", 1.0);
            config.params.set("hevc.sao_search_interval", 1.0);
            config.params.set("hevc.lambda_scale", 1.02);
        }
        match self {
            Preset::Adaptive => config.params.set("decision.winner_walk_steps", 1.0),
            Preset::Efficient => {
                config.params.set("decision.winner_walk_steps", 3.0);
                config.params.set("decision.final_stage", 1.0);
                config.params.set("hevc.coarse_inter_intra", 0.0);
            }
            // Balance the extra search against output size at dense's QP 28.
            Preset::Archive => config.params.set("hevc.lambda_scale", 1.24),
            Preset::Dense | Preset::Lean => {
                // Spend search time on smaller blocks only when quadrant
                // motion differs by >= 2 pixels and luma SAD drops >= 15%.
                config.params.set("planner.inter_floor_motion_gate", 2.0);
                config.params.set("planner.inter_floor_sad_ratio", 0.85);
                config.params.set("decision.winner_walk_steps", 2.0);
                if self == Preset::Lean {
                    lean::tune(&mut config.params, hint, w.saturating_mul(h));
                }
            }
        }
        Ok(config)
    }
}

#[derive(Default)]
enum State {
    #[default]
    Start,
    Key(Vec<u8>),
    Running(Worker<Vec<u8>>, usize),
}

#[derive(Default)]
pub(crate) struct Adaptive {
    state: State,
    preset: Preset,
    parallel: Option<Parallel>,
}

// Count even frames already encoded until their packets are muxed. All
// worker reply queues can hold this full budget so joining after an output
// error never waits for the caller to receive another packet.
const FRAMES_PER_WORKER: usize = 128;
const MAX_PARALLEL_BYTES: usize = 384 * 1024 * 1024;

fn fits_budget(frames: usize, bytes: usize, next: usize, limit: usize) -> bool {
    frames < limit
        && bytes
            .checked_add(next)
            .is_some_and(|n| n <= MAX_PARALLEL_BYTES)
}

struct Gop {
    worker: Worker<Vec<u8>>,
    sizes: VecDeque<usize>,
    closed: bool,
}

struct Parallel {
    max_workers: usize,
    workers: VecDeque<Gop>,
    key: Option<Vec<u8>>,
    frames: usize,
    bytes: usize,
}

impl Default for Parallel {
    fn default() -> Self {
        Self::with_parallelism(std::thread::available_parallelism().map_or(1, usize::from))
    }
}

impl Parallel {
    fn with_parallelism(cores: usize) -> Self {
        // Reserve a core for decoding and ordered muxing when possible.
        Self {
            max_workers: cores.saturating_sub(1).clamp(1, 4),
            workers: VecDeque::new(),
            key: None,
            frames: 0,
            bytes: 0,
        }
    }

    fn frame_limit(&self) -> usize {
        self.max_workers * FRAMES_PER_WORKER
    }

    fn drain_one(&mut self, mux: &mut Muxer<impl Write + Seek>) -> io::Result<()> {
        let gop = self
            .workers
            .front_mut()
            .ok_or_else(|| io::Error::other("parallel frame budget too small"))?;
        let packet = gop.worker.receive()?;
        let size = gop
            .sizes
            .pop_front()
            .ok_or_else(|| io::Error::other("unexpected worker result"))?;
        self.frames -= 1;
        self.bytes -= size;
        mux.push_hevc(&packet)
    }

    fn remove_oldest(&mut self, mux: &mut Muxer<impl Write + Seek>) -> io::Result<()> {
        while self.workers.front().is_some_and(|g| !g.sizes.is_empty()) {
            self.drain_one(mux)?;
        }
        self.workers.pop_front();
        Ok(())
    }

    fn reserve(&mut self, size: usize, mux: &mut Muxer<impl Write + Seek>) -> io::Result<()> {
        if size > MAX_PARALLEL_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "frame exceeds parallel budget",
            ));
        }
        while !fits_budget(self.frames, self.bytes, size, self.frame_limit()) {
            if self
                .workers
                .front()
                .is_some_and(|g| g.sizes.is_empty() && g.closed)
            {
                self.workers.pop_front();
            } else if self.workers.front().is_some_and(|g| !g.sizes.is_empty()) {
                self.drain_one(mux)?;
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "GOP lookahead exceeds parallel budget",
                ));
            }
        }
        self.frames += 1;
        self.bytes += size;
        Ok(())
    }

    fn push(
        &mut self,
        data: Vec<u8>,
        last: bool,
        size: (usize, usize),
        preset: Preset,
        config: impl FnOnce(MotionHint) -> io::Result<EncoderConfig>,
        mux: &mut Muxer<impl Write + Seek>,
    ) -> io::Result<()> {
        let pixels = size.0.checked_mul(size.1).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "frame dimensions overflow")
        })?;
        let expected = pixels.checked_mul(3).map(|n| n / 2).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "frame dimensions overflow")
        })?;
        if data.len() != expected || self.key.as_ref().is_some_and(|key| key.len() != expected) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid I420 frame size",
            ));
        }
        let starting = self.key.is_none() && self.workers.back().is_none_or(|g| g.closed);
        if starting && self.workers.len() == self.max_workers {
            self.remove_oldest(mux)?;
        }
        self.reserve(data.len(), mux)?;
        if starting && !last {
            self.key = Some(data);
            return Ok(());
        }
        if starting || self.key.is_some() {
            let hint = self.key.as_ref().map_or_else(MotionHint::default, |key| {
                MotionHint::measure(&key[..pixels], &data[..pixels], size.0, preset)
            });
            let worker = Worker::spawn_buffered(
                config(hint)?,
                true,
                MotionEncoder::encode,
                self.frame_limit(),
                self.frame_limit(),
            )?;
            self.workers.push_back(Gop {
                worker,
                sizes: VecDeque::new(),
                closed: false,
            });
            if let Some(key) = self.key.take() {
                let gop = self.workers.back_mut().unwrap();
                gop.worker.send(&Arc::new(key))?;
                gop.sizes.push_back(expected);
            }
        }
        let gop = self.workers.back_mut().unwrap();
        gop.worker.send(&Arc::new(data))?;
        gop.sizes.push_back(expected);
        gop.closed = last;
        Ok(())
    }
}

impl Adaptive {
    pub(crate) fn finish(&mut self, mux: &mut Muxer<impl Write + Seek>) -> io::Result<()> {
        if let Some(parallel) = self.parallel.as_mut() {
            if parallel.key.is_some() || parallel.workers.back().is_some_and(|g| !g.closed) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "unfinished GOP",
                ));
            }
            while !parallel.workers.is_empty() {
                parallel.remove_oldest(mux)?;
            }
        }
        Ok(())
    }

    pub(crate) fn push(
        &mut self,
        data: Vec<u8>,
        last: bool,
        size: (usize, usize),
        fps: FrameRate,
        qp: u8,
        mux: &mut Muxer<impl Write + Seek>,
    ) -> io::Result<()> {
        let config = |hint| self.preset.config(size, fps, qp, hint);
        if let Some(parallel) = &mut self.parallel {
            return parallel.push(data, last, size, self.preset, config, mux);
        }
        self.push_serial::<1>(data, last, size, fps, qp, |packet| mux.push_hevc(&packet))
    }

    pub(crate) fn push_serial<const DEPTH: usize>(
        &mut self,
        data: Vec<u8>,
        last: bool,
        size: (usize, usize),
        fps: FrameRate,
        qp: u8,
        mut emit: impl FnMut(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<()> {
        let config = |hint| self.preset.config(size, fps, qp, hint);
        let (mut worker, mut pending) = match std::mem::take(&mut self.state) {
            State::Start if !last => {
                self.state = State::Key(data);
                return Ok(());
            }
            State::Start => {
                // A final unpaired frame has no dependent pictures.
                let mut encoder = MotionEncoder::new(config(MotionHint::default())?, true)?;
                return emit(encoder.encode(&data)?);
            }
            State::Key(key) => {
                let pixels = size.0 * size.1;
                let hint =
                    MotionHint::measure(&key[..pixels], &data[..pixels], size.0, self.preset);
                // A sink error may drop the worker before any reply is read.
                // Allow room for every outstanding frame including the next send.
                let mut worker = Worker::spawn_buffered(
                    config(hint)?,
                    true,
                    MotionEncoder::encode,
                    DEPTH,
                    DEPTH + 1,
                )?;
                worker.send(&Arc::new(key))?;
                (worker, 1)
            }
            State::Running(worker, pending) => (worker, pending),
        };
        worker.send(&Arc::new(data))?;
        pending += 1;
        while pending > if last { 0 } else { DEPTH } {
            emit(worker.receive()?)?;
            pending -= 1;
        }
        if !last {
            self.state = State::Running(worker, pending);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn efficient_refines_motion_and_filtering_without_changing_the_gop() {
        let fps = FrameRate { num: 25, den: 1 };
        for discount in [0, 2, 4, 6] {
            let get = |mode: Adaptive| {
                mode.preset
                    .config(
                        (64, 64),
                        fps,
                        28,
                        MotionHint {
                            discount,
                            ..MotionHint::default()
                        },
                    )
                    .unwrap()
            };
            let fast = get(Adaptive::default());
            let fine = get(Adaptive::efficient());
            assert_eq!(fine.intra_period, 100);
            assert_eq!(fine.key_qp_offset, Some(discount));
            assert_eq!(fast.params.get("decision.winner_walk_steps"), Some(1.0));
            assert_eq!(fine.params.get("decision.winner_walk_steps"), Some(3.0));
            assert_eq!(fine.params.get("hevc.sao_search_interval"), Some(1.0));
            assert_eq!(fine.params.get("hevc.sao_stats_row_step"), Some(1.0));
            assert_eq!(fine.params.get("hevc.coarse_inter_intra"), Some(0.0));
        }
    }

    #[test]
    fn dense_opens_motion_splits_without_changing_key_or_stream_qp() {
        let fps = FrameRate {
            num: 30000,
            den: 1001,
        };
        for qp in [0, 28, 51] {
            for discount in [0, 2, 4, 6] {
                let get = |mode: Adaptive| {
                    mode.preset
                        .config(
                            (64, 64),
                            fps,
                            qp,
                            MotionHint {
                                discount,
                                ..MotionHint::default()
                            },
                        )
                        .unwrap()
                };
                let dense = get(Adaptive::dense());
                let efficient = get(Adaptive::efficient());
                let threshold = "planner.inter_floor_motion_gate";
                assert_eq!(dense.params.get(threshold), Some(2.0));
                assert_eq!(
                    dense.params.get("planner.inter_floor_sad_ratio"),
                    Some(0.85)
                );
                assert_eq!(dense.params.get("decision.winner_walk_steps"), Some(2.0));
                assert_eq!(efficient.params.get(threshold).unwrap_or(0.0), 0.0);
                assert_eq!(dense.intra_period, 120);
                assert_eq!(dense.key_qp_offset, Some(discount));
                assert_eq!(dense.quantizer, u32::from(qp));
            }
        }
    }

    #[test]
    fn archive_uses_veryslow_with_stream_overrides() {
        let fps = FrameRate { num: 25, den: 1 };
        let config = Adaptive::archive()
            .preset
            .config(
                (64, 64),
                fps,
                28,
                MotionHint {
                    discount: 6,
                    ..MotionHint::default()
                },
            )
            .unwrap();
        let preset = nanocodec::preset_params(nanocodec::Codec::Hevc, 1, "veryslow").unwrap();
        for name in [
            "analysis.predict_trigger",
            "decision.winner_walk_steps",
            "quant.trellis_states",
            "planner.inter_floor_motion_gate",
            "planner.inter_floor_sad_ratio",
        ] {
            assert_eq!(config.params.get(name), preset.get(name), "{name}");
        }
        for (name, value) in [
            ("hevc.scaling_list", 0.0),
            ("hevc.chroma_qp_offset", 0.0),
            ("hevc.lambda_scale", 1.24),
        ] {
            assert_eq!(config.params.get(name), Some(value));
        }
        assert_eq!(config.key_qp_offset, Some(6));
        assert_eq!(config.intra_period, 100);
    }

    #[test]
    fn key_budget_tracks_reuse_at_thresholds() {
        let still = [84; 64 * 64];
        for (delta, expected) in [(0, 6), (2, 6), (3, 4), (15, 4), (16, 2)] {
            assert_eq!(
                MotionHint::measure(&still, &[84 + delta; 64 * 64], 64, Preset::Lean).discount,
                expected
            );
        }
    }

    #[test]
    fn range_pipeline_buffers_three_frames_and_drains_on_last() {
        let mut stream = Adaptive::dense();
        let mut packets = Vec::new();
        for i in 0..7 {
            stream
                .push_serial::<3>(
                    vec![80 + i; 64 * 64 * 3 / 2],
                    i == 6,
                    (64, 64),
                    FrameRate { num: 2, den: 1 },
                    28,
                    |packet| {
                        packets.push(packet);
                        Ok(())
                    },
                )
                .unwrap();
            assert_eq!(packets.len(), [0, 0, 0, 1, 2, 3, 7][i as usize]);
        }
        assert!(matches!(stream.state, State::Start));
        assert!(packets.iter().all(|packet| !packet.is_empty()));
    }

    #[test]
    fn first_packet_failure_closes_worker_with_three_outstanding_replies() {
        let mut stream = Adaptive::dense();
        for i in 0..4 {
            let result = stream.push_serial::<3>(
                vec![80 + i; 64 * 64 * 3 / 2],
                false,
                (64, 64),
                FrameRate { num: 2, den: 1 },
                28,
                |_| Err(io::Error::other("closed sink")),
            );
            if i < 3 {
                result.unwrap();
            } else {
                assert_eq!(result.unwrap_err().to_string(), "closed sink");
            }
        }
        assert!(matches!(stream.state, State::Start));
    }

    #[test]
    fn changing_motion_keeps_one_decoder_configuration_and_flushes_tail() {
        let fps = FrameRate { num: 1, den: 1 };
        let mut output = Cursor::new(Vec::new());
        let mut mux =
            Muxer::new_hevc(&mut output, 64, 64, crate::mp4::Rate { num: 1, den: 1 }).unwrap();
        let mut stream = Adaptive::default();
        let samples = [90, 90, 90, 90, 90, 125, 90, 125, 42];
        for (i, y) in samples.into_iter().enumerate() {
            let data = vec![y; 64 * 64 * 3 / 2];
            let last = i % 4 == 3 || i == 8;
            stream
                .push(data, last, (64, 64), fps, 28, &mut mux)
                .unwrap();
            assert_eq!(matches!(stream.state, State::Start), last);
        }
        mux.finish().unwrap();
        let bytes = output.into_inner();
        let stsz = bytes.windows(4).rposition(|w| w == b"stsz").unwrap();
        assert_eq!(&bytes[stsz + 12..stsz + 16], &9u32.to_be_bytes());
    }

    #[test]
    fn parallel_matches_serial_for_short_gops_and_single_tail() {
        fn encode(parallel: bool, preset: Preset, count: usize) -> Vec<u8> {
            let mut output = Cursor::new(Vec::new());
            let rate = crate::mp4::Rate { num: 1, den: 1 };
            let mut mux = Muxer::new_hevc(&mut output, 64, 64, rate).unwrap();
            let mut stream = match (preset, parallel) {
                (Preset::Lean, _) => Adaptive::lean(parallel),
                (Preset::Archive, true) => Adaptive::archive_parallel(),
                (Preset::Archive, false) => Adaptive::archive(),
                (Preset::Dense, true) => Adaptive::dense_parallel(),
                (Preset::Dense, false) => Adaptive::dense(),
                _ => unreachable!(),
            };
            for i in 0..count {
                let value = if i % 5 == 0 { 42 } else { 90 + (i % 3) as u8 };
                let last = i % 4 == 3 || i + 1 == count;
                stream
                    .push(
                        vec![value; 64 * 64 * 3 / 2],
                        last,
                        (64, 64),
                        FrameRate { num: 1, den: 1 },
                        28,
                        &mut mux,
                    )
                    .unwrap();
            }
            stream.finish(&mut mux).unwrap();
            mux.finish().unwrap();
            output.into_inner()
        }
        for count in [1, 2, 4, 5, 9, 17] {
            for preset in [Preset::Dense, Preset::Archive, Preset::Lean] {
                assert_eq!(encode(true, preset, count), encode(false, preset, count));
            }
        }
    }

    #[test]
    fn four_small_gops_can_overlap_on_a_many_core_host() {
        if std::thread::available_parallelism().map_or(1, usize::from) < 5 {
            return;
        }
        for mut stream in [Adaptive::dense_parallel(), Adaptive::archive_parallel()] {
            let mut output = Cursor::new(Vec::new());
            let rate = crate::mp4::Rate { num: 25, den: 1 };
            let mut mux = Muxer::new_hevc(&mut output, 64, 64, rate).unwrap();
            for i in 0..401 {
                stream
                    .push(
                        vec![90; 6144],
                        i % 100 == 99 || i == 400,
                        (64, 64),
                        FrameRate { num: 25, den: 1 },
                        28,
                        &mut mux,
                    )
                    .unwrap();
                if i >= 301 {
                    assert_eq!(stream.parallel.as_ref().unwrap().workers.len(), 4);
                }
            }
            stream.finish(&mut mux).unwrap();
            mux.finish().unwrap();
        }
    }

    #[test]
    fn worker_limits_and_budgets_scale_with_available_cores() {
        for (cores, workers) in [(1, 1), (2, 1), (3, 2), (5, 4), (64, 4)] {
            let parallel = Parallel::with_parallelism(cores);
            assert_eq!(parallel.max_workers, workers);
            let limit = parallel.frame_limit();
            assert_eq!(limit, workers * 128);
            assert!(fits_budget(limit - 1, 0, 1, limit));
            assert!(!fits_budget(limit, 0, 1, limit));
        }
        assert!(!fits_budget(512, 0, 1, 512));
    }

    #[test]
    fn fifth_gop_drains_the_oldest_for_each_worker_limit() {
        for workers in [1, 2, 4] {
            let mut output = Cursor::new(Vec::new());
            let mut mux =
                Muxer::new_hevc(&mut output, 64, 64, crate::mp4::Rate { num: 1, den: 1 }).unwrap();
            let mut stream = Adaptive::dense_parallel();
            stream.parallel = Some(Parallel::with_parallelism(workers + 1));
            for i in 0..5 {
                stream
                    .push(
                        vec![90; 6144],
                        true,
                        (64, 64),
                        FrameRate { num: 1, den: 1 },
                        28,
                        &mut mux,
                    )
                    .unwrap();
                let parallel = stream.parallel.as_ref().unwrap();
                assert_eq!(parallel.workers.len(), (i + 1).min(workers));
                assert_eq!(parallel.frames, (i + 1).min(workers));
            }
            stream.finish(&mut mux).unwrap();
        }
    }

    #[test]
    fn parallel_budget_counts_key_and_pending_frames() {
        assert!(fits_budget(127, 127 * 1024, 1024, 128));
        assert!(!fits_budget(128, 128 * 1024, 1024, 128));
        assert!(fits_budget(1, MAX_PARALLEL_BYTES - 1, 1, 128));
        assert!(!fits_budget(1, MAX_PARALLEL_BYTES, 1, 128));
        assert!(!fits_budget(0, 0, MAX_PARALLEL_BYTES + 1, 128));
        assert!(!fits_budget(1, usize::MAX, 1, 128));
    }

    #[test]
    fn parallel_limits_pending_and_drains_before_fifth_gop() {
        let mut output = Cursor::new(Vec::new());
        let mut mux =
            Muxer::new_hevc(&mut output, 64, 64, crate::mp4::Rate { num: 60, den: 1 }).unwrap();
        let mut stream = Adaptive::dense_parallel();
        let frame_size = 64 * 64 * 3 / 2;
        stream.parallel = Some(Parallel::with_parallelism(5));
        for i in 0..521 {
            let last = i % 130 == 129 || i == 520;
            stream
                .push(
                    vec![90; frame_size],
                    last,
                    (64, 64),
                    FrameRate { num: 60, den: 1 },
                    28,
                    &mut mux,
                )
                .unwrap();
            let parallel = stream.parallel.as_ref().unwrap();
            assert!(parallel.workers.len() <= 4);
            assert!(parallel.frames <= 512);
            assert_eq!(parallel.bytes, parallel.frames * frame_size);
            if i == 0 {
                assert_eq!(parallel.frames, 1);
            }
            if i == 512 {
                assert_eq!(parallel.frames, 512);
            }
        }
        stream.finish(&mut mux).unwrap();
        let parallel = stream.parallel.as_ref().unwrap();
        assert_eq!(
            (parallel.workers.len(), parallel.frames, parallel.bytes),
            (0, 0, 0)
        );
        mux.finish().unwrap();
    }

    #[test]
    fn parallel_propagates_sink_failure_with_workers_pending() {
        use std::{cell::Cell, rc::Rc};
        struct Sink {
            inner: Cursor<Vec<u8>>,
            fail: Rc<Cell<bool>>,
        }
        impl Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if self.fail.get() {
                    return Err(io::Error::other("sink failed"));
                }
                self.inner.write(bytes)
            }
            fn flush(&mut self) -> io::Result<()> {
                self.inner.flush()
            }
        }
        impl Seek for Sink {
            fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
                self.inner.seek(pos)
            }
        }
        let fail = Rc::new(Cell::new(false));
        let sink = Sink {
            inner: Cursor::new(Vec::new()),
            fail: fail.clone(),
        };
        let mut mux = Muxer::new_hevc(sink, 64, 64, crate::mp4::Rate { num: 1, den: 1 }).unwrap();
        let mut stream = Adaptive::dense_parallel();
        stream.parallel = Some(Parallel::with_parallelism(5));
        for i in 0..512 {
            stream
                .push(
                    vec![90; 64 * 64 * 3 / 2],
                    i % 128 == 127,
                    (64, 64),
                    FrameRate { num: 1, den: 1 },
                    28,
                    &mut mux,
                )
                .unwrap();
        }
        fail.set(true);
        assert!(stream.finish(&mut mux).is_err());
    }
}
