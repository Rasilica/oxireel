//! Parallel decoding from AVC IDRs into closed HEVC GOP ranges.
use super::{Size, gops::Gops};
use crate::mp4::demux::{AvcIndex, avc_index};
use nanocodec::FrameRate;
use std::{
    io::{self, Read, Seek},
    ops::Range,
    sync::mpsc,
    thread,
};

const BATCH_BYTES: usize = 24 * 1024 * 1024;

#[derive(Debug, PartialEq)]
struct Span {
    decode: Range<usize>,
    output: Range<usize>,
}

fn lane_limit((w, h): (u16, u16), cores: usize) -> usize {
    let pixels = usize::from(w) * usize::from(h);
    if pixels < 1280 * 720 {
        return 0;
    }
    let limit = if pixels >= 3840 * 2160 {
        2
    } else if pixels < 1920 * 1080 {
        6
    } else {
        4
    };
    (cores / 2).min(limit)
}

// Ranks are a permutation. Only restart after a presentation-closed prefix.
fn plan(
    ranks: &[u32],
    period: usize,
    lanes: usize,
    mut idr: impl FnMut(usize) -> io::Result<bool>,
) -> io::Result<Vec<Span>> {
    let mut boundaries = Vec::new();
    let mut starts = vec![(0, 0)];
    let mut high = 0;
    for (i, &rank) in ranks.iter().enumerate() {
        if i > 0 && high < i && rank as usize == i && idr(i)? {
            let cut = i.next_multiple_of(period);
            if cut < ranks.len() {
                if starts.last().unwrap().0 == cut {
                    starts.pop();
                }
                starts.push((cut, i));
            }
        }
        high = high.max(rank as usize);
        if high == i {
            boundaries.push(i + 1);
        }
    }
    if starts.len() < 2 || lanes < 2 {
        return Ok(vec![]);
    }
    // For short sources avoid an extra window just for a partial tail.
    // On longer ones don't merge independent IDRs to fill the last window:
    // every other worker would wait for the doubled spans to finish.
    let windows = ranks.len().div_ceil(period).div_ceil(2 * lanes);
    let n = if starts.len() < 2 * lanes {
        lanes.min(starts.len())
    } else {
        (windows * lanes).min(starts.len())
    };
    let mut selected = vec![(0, 0)];
    let mut from = 1;
    for k in 1..n {
        let target = (ranks.len() as u64 * k as u64 / n as u64) as usize;
        let last = starts.len() - (n - k);
        let right = starts
            .partition_point(|&(cut, _)| cut < target)
            .clamp(from, last);
        let index = if right > from
            && starts[right - 1].0.abs_diff(target) <= starts[right].0.abs_diff(target)
        {
            right - 1
        } else {
            right
        };
        selected.push(starts[index]);
        from = index + 1;
    }
    selected.push((ranks.len(), 0));
    Ok(selected
        .windows(2)
        .map(|pair| {
            let (start, decode) = pair[0];
            let end = pair[1].0;
            // Finish any reordered B pictures before closing this decoder.
            let stop = boundaries[boundaries.partition_point(|&b| b < end)];
            Span {
                decode: decode..stop,
                output: start..end,
            }
        })
        .collect())
}

pub(super) struct Job {
    index: AvcIndex,
    spans: Vec<Span>,
    period: usize,
    lanes: usize,
}

pub(super) fn prepare(
    input: &mut (impl Read + Seek),
    track: u32,
    count: u32,
    period: u32,
) -> io::Result<Option<Job>> {
    let cores = thread::available_parallelism().map_or(1, usize::from);
    if cores < 4 || count <= period {
        return Ok(None);
    }
    let index = avc_index(input, track)?;
    let lanes = lane_limit(index.dimensions, cores);
    if lanes < 2 {
        return Ok(None);
    }
    if index.ranks.len() != count as usize {
        return Err(io::Error::other("unexpected AVC sample count"));
    }
    let period = period as usize;
    let spans = plan(&index.ranks, period, lanes, |i| index.is_idr(input, i))?;
    Ok((!spans.is_empty()).then_some(Job {
        index,
        spans,
        period,
        lanes,
    }))
}

type Packets = (Size, Vec<Vec<u8>>);

// The caller owns both streams, including readers/writers that aren't Send.
// Each worker waits for its one sample before asking for another.
enum Event {
    Read(usize, bool, mpsc::Sender<Vec<u8>>),
    Ready,
    Done(usize, io::Result<()>),
}

fn closed<T>(_: T) -> io::Error {
    io::Error::other("range channel closed")
}

impl Job {
    fn decode(
        &self,
        span: &Span,
        events: &mpsc::Sender<Event>,
        mut output: impl FnMut(Size, Vec<u8>, bool) -> io::Result<()>,
    ) -> io::Result<()> {
        let base = span.decode.start;
        let mut index = base;
        crate::decode::decode_units(
            |visit| {
                for i in span.decode.clone() {
                    let (tx, rx) = mpsc::channel();
                    events.send(Event::Read(i, i == base, tx)).map_err(closed)?;
                    let unit = rx.recv().map_err(closed)?;
                    visit(&unit, self.index.ranks[i] - base as u32)?;
                }
                Ok(())
            },
            |w, h, data| {
                if span.output.contains(&index) {
                    let last = (index + 1).is_multiple_of(self.period)
                        || index + 1 == self.index.ranks.len();
                    output((w, h), data, last)?;
                }
                index += 1;
                Ok(())
            },
        )?;
        if index != span.decode.end {
            return Err(io::Error::other("missing range frames"));
        }
        Ok(())
    }

    fn encode(
        &self,
        span: &Span,
        fps: FrameRate,
        qp: u8,
        tx: mpsc::SyncSender<Packets>,
        events: &mpsc::Sender<Event>,
    ) -> io::Result<()> {
        let mut encoder = Gops::new(false);
        let mut packets = Vec::new();
        let mut bytes = 0;
        let send = |size, packets| {
            tx.send((size, packets)).map_err(closed)?;
            events.send(Event::Ready).map_err(closed)
        };
        self.decode(span, events, |size, data, last| {
            // Keep the encoder busy across bursts of reordered B pictures.
            encoder.push_serial::<3>(data, last, size, fps, qp, |packet| {
                bytes += packet.len();
                packets.push(packet);
                if bytes >= BATCH_BYTES || packets.len() >= 256 {
                    send(size, std::mem::take(&mut packets))?;
                    bytes = 0;
                }
                Ok(())
            })?;
            if last && !packets.is_empty() {
                send(size, std::mem::take(&mut packets))?;
                bytes = 0;
            }
            Ok(())
        })
    }

    fn window(
        &self,
        input: &mut (impl Read + Seek),
        spans: &[Span],
        fps: FrameRate,
        qp: u8,
        emit: &mut impl FnMut(Size, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        thread::scope(|scope| {
            let (events, requests) = mpsc::channel();
            let mut queues = Vec::new();
            for (lane, span) in spans.iter().enumerate() {
                let (tx, rx) = mpsc::sync_channel(2);
                let events = events.clone();
                thread::Builder::new().spawn_scoped(scope, move || {
                    let result =
                        std::panic::catch_unwind(|| self.encode(span, fps, qp, tx, &events))
                            .unwrap_or_else(|_| Err(io::Error::other("range worker panicked")));
                    // The caller may already have left on a read or write error.
                    let _ = events.send(Event::Done(lane, result));
                })?;
                queues.push(rx);
            }
            drop(events);
            let mut done = vec![false; spans.len()];
            let mut next = 0;
            let mut written = 0;
            // Dropping the queues and all pending replies on error wakes
            // blocked workers before the scoped threads are joined.
            while next < spans.len() {
                match requests.recv().map_err(closed)? {
                    Event::Read(i, restart, reply) => {
                        reply
                            .send(self.index.read(input, i, restart)?)
                            .map_err(closed)?;
                        continue;
                    }
                    Event::Ready => {}
                    Event::Done(lane, result) => {
                        result?;
                        done[lane] = true;
                    }
                }
                while next < spans.len() {
                    for (size, packets) in queues[next].try_iter() {
                        for packet in packets {
                            emit(size, &packet)?;
                            written += 1;
                        }
                    }
                    if !done[next] {
                        break;
                    }
                    if written != spans[next].output.len() {
                        return Err(io::Error::other("incomplete HEVC output"));
                    }
                    next += 1;
                    written = 0;
                }
            }
            Ok(())
        })
    }

    pub(super) fn run(
        &self,
        input: &mut (impl Read + Seek),
        fps: FrameRate,
        qp: u8,
        mut emit: impl FnMut(Size, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        for spans in self.spans.chunks(self.lanes) {
            self.window(input, spans, fps, qp, &mut emit)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_file_keeps_parallel_ranges() {
        use std::io::{Cursor, SeekFrom, Write};
        if thread::available_parallelism().map_or(1, usize::from) < 4 {
            return;
        }
        let mut source = Cursor::new(Vec::new());
        crate::encode::encode(&vec![96; 64 * 64 * 3 / 2 * 41][..], &mut source, 64, 64, 1).unwrap();
        let mut bytes = source.into_inner();
        // Override only the sample-entry scheduling hint to keep the fixture tiny.
        let at = bytes.windows(4).rposition(|w| w == b"avc1").unwrap() + 28;
        bytes[at..at + 4].copy_from_slice(&[5, 0, 2, 208]);
        let path = std::env::temp_dir().join(format!("oxireel-large-{}.mp4", std::process::id()));
        let mut file = std::fs::File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        file.write_all(&bytes).unwrap();
        file.write_all(&[64, 0, 0, 0, b'f', b'r', b'e', b'e'])
            .unwrap();
        file.set_len(bytes.len() as u64 + (1 << 30)).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        let result = prepare(&mut file, 0, 41, 4);
        drop(file);
        std::fs::remove_file(path).unwrap();
        assert!(result.unwrap().is_some());
    }

    fn schedule(ranks: &[u32], interval: usize, period: usize, lanes: usize) -> Vec<Span> {
        plan(ranks, period, lanes, |i| Ok(i.is_multiple_of(interval))).unwrap()
    }

    #[test]
    fn long_inputs_use_multiple_windows_and_limit_4k_workers() {
        assert_eq!(lane_limit((3840, 2160), 12), 2);
        assert_eq!(lane_limit((1920, 1080), 12), 4);
        assert_eq!(lane_limit((1280, 720), 4), 2);
        assert_eq!(lane_limit((1280, 720), 12), 6);
        assert_eq!(lane_limit((1280, 720), 64), 6);
        assert_eq!(lane_limit((3840, 2160), 64), 2);
        assert_eq!(lane_limit((640, 360), 12), 0);
        let ranks = (0..100_003).collect::<Vec<_>>();
        let spans = schedule(&ranks, 60, 100, 4);
        assert!(spans.len() > 4);
        assert!(spans.iter().all(|s| s.output.len() <= 400));
        assert!(
            spans
                .iter()
                .flat_map(|s| s.output.clone())
                .eq(0..ranks.len())
        );
    }

    #[test]
    fn short_gops_do_not_merge_independent_ranges_to_fill_the_last_window() {
        let ranks = (0..900).collect::<Vec<_>>();
        let spans = schedule(&ranks, 12, 4, 4);
        assert_eq!(spans.iter().map(|s| s.output.len()).max(), Some(12));
        assert_eq!(spans.len(), 75);
        assert!(spans.iter().flat_map(|s| s.output.clone()).eq(0..900));
    }

    #[test]
    fn nonaligned_idrs_warm_up_without_double_output() {
        let mut input = (0..26).collect::<Vec<_>>();
        input[7] = 8;
        input[8] = 7;
        assert_eq!(
            schedule(&input, 6, 8, 4),
            [
                Span {
                    decode: 0..9,
                    output: 0..8
                },
                Span {
                    decode: 6..16,
                    output: 8..16
                },
                Span {
                    decode: 12..24,
                    output: 16..24
                },
                Span {
                    decode: 24..26,
                    output: 24..26
                },
            ]
        );
    }

    #[test]
    fn rejects_boundaries_with_crossing_display_order_or_no_idr() {
        let mut input = (0..16).collect::<Vec<_>>();
        input[7] = 9;
        input[9] = 7;
        assert!(schedule(&input, 8, 8, 4).is_empty());
        assert!(schedule(&input, 20, 8, 4).is_empty());
        assert!(schedule(&input, 8, 8, 1).is_empty());
    }

    #[test]
    fn drain_in_order_and_release_full_queues_on_sink_failure() {
        use std::io::Cursor;
        let mut source = Cursor::new(Vec::new());
        crate::encode::encode(&vec![96; 64 * 64 * 3 / 2 * 41][..], &mut source, 64, 64, 1).unwrap();
        let index = avc_index(&mut source, 0).unwrap();
        let spans = plan(&index.ranks, 4, 2, |i| {
            Ok((16..=20).contains(&i) && index.is_idr(&mut source, i)?)
        })
        .unwrap();
        assert_eq!(spans.len(), 2);
        let job = Job {
            index,
            spans,
            period: 4,
            lanes: 2,
        };
        let fps = FrameRate { num: 1, den: 1 };
        let qp = 28;
        let mut parallel = Vec::new();
        job.run(&mut source, fps, qp, |size, data| {
            assert_eq!(size, (64, 64));
            parallel.push(data.to_vec());
            Ok(())
        })
        .unwrap();
        let mut serial = Vec::new();
        let mut gops = Gops::new(false);
        let mut seen = 0;
        crate::decode::decode_owned(&mut source, 0, |w, h, data| {
            seen += 1;
            let last = seen == 41 || seen % 4 == 0;
            gops.push_serial::<1>(data, last, (w, h), fps, qp, |packet| {
                serial.push(packet);
                Ok(())
            })
        })
        .unwrap();
        assert_eq!(parallel.len(), 41);
        assert!(parallel == serial, "ranges changed the video");
        let err = job
            .run(&mut source, fps, qp, |_, _| {
                Err(io::Error::other("sink failed"))
            })
            .unwrap_err();
        assert_eq!(err.to_string(), "sink failed");
        // A corrupt final sample should abort even if earlier GOPs were emitted.
        let bytes = source.get_mut();
        let mdat = bytes.windows(4).position(|w| w == b"mdat").unwrap();
        let end =
            mdat - 4 + u64::from_be_bytes(bytes[mdat + 4..mdat + 12].try_into().unwrap()) as usize;
        bytes[end - 3..end].copy_from_slice(&[0, 0, 1]);
        assert!(job.run(&mut source, fps, qp, |_, _| Ok(())).is_err());
        source.get_mut().clear();
        assert!(job.run(&mut source, fps, qp, |_, _| Ok(())).is_err());
    }

    #[test]
    fn high_resolution_benchmarks_use_independent_decoders() {
        for (len, interval, period, lanes) in [(1088, 250, 120, 4), (260, 76, 100, 2)] {
            let spans = schedule(&(0..len).collect::<Vec<_>>(), interval, period, lanes);
            assert_eq!(spans.len(), lanes);
            assert_eq!(
                spans
                    .iter()
                    .flat_map(|s| s.output.clone())
                    .collect::<Vec<_>>(),
                (0..len as usize).collect::<Vec<_>>()
            );
            for span in spans {
                assert!(span.decode.start.is_multiple_of(interval));
                assert!(span.output.start.is_multiple_of(period));
                assert!(span.output.start - span.decode.start < period);
            }
        }
    }
}
