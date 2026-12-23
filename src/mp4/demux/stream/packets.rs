//! One decode timeline for native TS and RTMP delivery.
use super::*;
use std::{fs::File, io::BufReader, path::Path};
type Source = Parser<BufReader<File>>;
pub(crate) struct Packet {
    pub data: Vec<u8>,
    pub dts: u64,
    pub pts: u64,
    pub key: bool,
    pub video: bool,
}
pub(crate) struct Input {
    source: Source,
    pub avcc: Vec<u8>,
    pub asc: Option<Vec<u8>>,
    samples: std::vec::IntoIter<(i64, i64, bool, Sample)>,
    bias: i64,
}
fn ticks(time: i64, scale: u32) -> io::Result<i64> {
    i64::try_from((i128::from(time) * 90000).div_euclid(i128::from(scale)))
        .map_err(|_| invalid("time overflow"))
}
fn config(p: &mut Source, index: u32) -> io::Result<Vec<u8>> {
    let (_, boxes, _, _) = track_tables(p, index)?;
    let sd = unique(&boxes, b"stsd")?;
    let entry = unique(&p.children(sd.start + 8, sd.end)?, b"avc1")?;
    let avcc = unique(&p.children(entry.start + 78, entry.end)?, b"avcC")?;
    if avcc.end - avcc.start > 1 << 20 {
        return Err(invalid("AVC configuration too large"));
    }
    let mut data = vec![0; (avcc.end - avcc.start) as usize];
    p.input.seek(SeekFrom::Start(avcc.start))?;
    p.input.read_exact(&mut data)?;
    avc_config(&data)?;
    Ok(data)
}
impl Input {
    pub fn open(path: &Path) -> io::Result<Self> {
        if !path.metadata()?.is_file() {
            return Err(invalid("expected regular MP4 file"));
        }
        let mut input = BufReader::new(File::open(path)?);
        let (index, _, _, audio) = native::inspect(&mut input)?;
        let mut p = Parser { input, boxes: 0 };
        let end = p.input.seek(SeekFrom::End(0))?;
        let moov = unique(&p.children(0, end)?, b"moov")?;
        let atoms: Vec<_> = p
            .children(moov.start, moov.end)?
            .into_iter()
            .filter(|a| &a.name == b"trak")
            .collect();
        let avcc = config(&mut p, index)?;
        let mut samples = Vec::new();
        for (i, atom) in atoms.into_iter().enumerate() {
            let video = i == index as usize;
            let track = read_track(&mut p, i as u32, atom)?;
            let children = p.children(atom.start, atom.end)?;
            let edit = native::edit(&mut p, &children)?;
            let mut time = -i64::from(edit.map_or(0, |(_, offset)| offset));
            for s in track.samples {
                if s.size as usize > MAX_SAMPLE_BYTES {
                    return Err(invalid("oversized access unit"));
                }
                let dts = ticks(time, track.scale)?;
                let pts = ticks(time + i64::from(s.cts), track.scale)?;
                samples.push((dts, pts, video, s));
                time += i64::from(s.duration);
            }
        }
        samples.sort_by_key(|s| s.0);
        let bias = -samples
            .iter()
            .map(|s| s.0.min(s.1))
            .min()
            .ok_or_else(|| invalid("no samples"))?;
        Ok(Self {
            source: p,
            avcc,
            asc: audio.map(|a| a.asc),
            samples: samples.into_iter(),
            bias,
        })
    }
    pub fn next_packet(&mut self) -> io::Result<Option<Packet>> {
        let Some((d, p, video, s)) = self.samples.next() else {
            return Ok(None);
        };
        let mut data = vec![0; s.size as usize];
        self.source.input.seek(SeekFrom::Start(s.pos))?;
        self.source.input.read_exact(&mut data)?;
        Ok(Some(Packet {
            data,
            dts: (d + self.bias) as u64,
            pts: (p + self.bias) as u64,
            video,
            key: s.sync,
        }))
    }
}
