//! Closed GOPs, each on its own encoder. The first two frames of a GOP choose its settings.
//! Only the caller writes to the MP4, in presentation order.
use super::{
    Size, lean,
    pattern::MotionHint,
    worker::{FrameEncoder, Worker},
};
use crate::mp4::mux::Muxer;
use nanocodec::{EncoderConfig, FrameRate};
use std::{
    collections::VecDeque,
    io::{self, Seek, Write},
};

#[derive(Default)]
enum State {
    #[default]
    Start,
    Key(Vec<u8>),
    Running(Worker, usize),
}

#[derive(Default)]
pub(super) struct Gops {
    state: State,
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
    worker: Worker,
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
        size: Size,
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
                MotionHint::measure(&key[..pixels], &data[..pixels], size.0)
            });
            let worker = Worker::spawn(config(hint)?, self.frame_limit(), self.frame_limit())?;
            self.workers.push_back(Gop {
                worker,
                sizes: VecDeque::new(),
                closed: false,
            });
            if let Some(key) = self.key.take() {
                let gop = self.workers.back_mut().unwrap();
                gop.worker.send(key)?;
                gop.sizes.push_back(expected);
            }
        }
        let gop = self.workers.back_mut().unwrap();
        gop.worker.send(data)?;
        gop.sizes.push_back(expected);
        gop.closed = last;
        Ok(())
    }
}

impl Gops {
    pub(super) fn new(parallel: bool) -> Self {
        Self {
            state: State::Start,
            parallel: parallel.then(Parallel::default),
        }
    }

    pub(super) fn finish(&mut self, mux: &mut Muxer<impl Write + Seek>) -> io::Result<()> {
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

    pub(super) fn push(
        &mut self,
        data: Vec<u8>,
        last: bool,
        size: Size,
        fps: FrameRate,
        qp: u8,
        mux: &mut Muxer<impl Write + Seek>,
    ) -> io::Result<()> {
        let config = |hint| lean::config(size, fps, qp, hint);
        if let Some(parallel) = &mut self.parallel {
            return parallel.push(data, last, size, config, mux);
        }
        self.push_serial::<1>(data, last, size, fps, qp, |packet| mux.push_hevc(&packet))
    }

    pub(super) fn push_serial<const DEPTH: usize>(
        &mut self,
        data: Vec<u8>,
        last: bool,
        size: Size,
        fps: FrameRate,
        qp: u8,
        mut emit: impl FnMut(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<()> {
        let config = |hint| lean::config(size, fps, qp, hint);
        let (mut worker, mut pending) = match std::mem::take(&mut self.state) {
            State::Start if !last => {
                self.state = State::Key(data);
                return Ok(());
            }
            State::Start => {
                // A final unpaired frame has no dependent pictures.
                let mut encoder = FrameEncoder::new(config(MotionHint::default())?)?;
                return emit(encoder.encode(&data)?);
            }
            State::Key(key) => {
                let pixels = size.0 * size.1;
                let hint = MotionHint::measure(&key[..pixels], &data[..pixels], size.0);
                // A sink error may drop the worker before any reply is read.
                // Allow room for every outstanding frame including the next send.
                let mut worker = Worker::spawn(config(hint)?, DEPTH, DEPTH + 1)?;
                worker.send(key)?;
                (worker, 1)
            }
            State::Running(worker, pending) => (worker, pending),
        };
        worker.send(data)?;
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
    fn key_budget_tracks_reuse_at_thresholds() {
        let still = [84; 64 * 64];
        for (delta, expected) in [(0, 6), (2, 6), (3, 4), (15, 4), (16, 2)] {
            assert_eq!(
                MotionHint::measure(&still, &[84 + delta; 64 * 64], 64).discount,
                expected
            );
        }
    }

    #[test]
    fn range_pipeline_buffers_three_frames_and_drains_on_last() {
        let mut stream = Gops::new(false);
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
        let mut stream = Gops::new(false);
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
        let mut stream = Gops::new(false);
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
        fn encode(parallel: bool, count: usize) -> Vec<u8> {
            let mut output = Cursor::new(Vec::new());
            let rate = crate::mp4::Rate { num: 1, den: 1 };
            let mut mux = Muxer::new_hevc(&mut output, 64, 64, rate).unwrap();
            let mut stream = Gops::new(parallel);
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
            assert_eq!(encode(true, count), encode(false, count));
        }
    }

    #[test]
    fn four_small_gops_can_overlap_on_a_many_core_host() {
        if std::thread::available_parallelism().map_or(1, usize::from) < 5 {
            return;
        }
        let mut stream = Gops::new(true);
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
            let mut stream = Gops::new(true);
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
        let mut stream = Gops::new(true);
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
        let mut stream = Gops::new(true);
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
