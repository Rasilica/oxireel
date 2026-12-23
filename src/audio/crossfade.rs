use super::*;
use std::io::Read;

fn blend(mut input: impl Read, mut out: impl Write, prefix: u64, frames: u64) -> io::Result<()> {
    if io::copy(&mut input.by_ref().take(prefix * 4), &mut out)? != prefix * 4 {
        return Err(invalid("short audio"));
    }
    let mut tail = vec![0; frames as usize * 4];
    input.read_exact(&mut tail)?;
    let mut next = [0; 4];
    for (i, frame) in tail.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        input.read_exact(&mut next)?;
        for (a, b) in frame
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(next.as_chunks::<2>().0)
        {
            let x = i64::from(i16::from_le_bytes(*a));
            let y = i64::from(i16::from_le_bytes(*b));
            let value = x + (y - x) * (i as i64 + 1) / (frames as i64 + 1);
            *a = (value as i16).to_le_bytes();
        }
    }
    out.write_all(&tail)?;
    io::copy(&mut input, &mut out)?;
    out.flush()
}

pub(crate) fn crossfade(
    inputs: &[PathBuf],
    video: &Path,
    out: &Path,
    rate: Rate,
    first: u32,
    n: u32,
) -> io::Result<()> {
    let start = boundary(u64::from(first - n), rate);
    let count = boundary(u64::from(first), rate) - start;
    let fx = Effects {
        volume: 100,
        fade_in_ms: 0,
        fade_out_ms: 0,
    };
    pipe(
        |writer| {
            pipe(
                |w| soundtrack(inputs, w, fx),
                |r| blend(BufReader::new(r), writer, start, count),
            )
        },
        |reader| codec::mux(video, reader, out, 192),
    )
}

#[test]
fn midpoint() {
    let raw = [0i16, 0, 10, -10, 30, -30, 40, -40]
        .map(i16::to_le_bytes)
        .concat();
    let mut out = vec![];
    blend(&raw[..], &mut out, 1, 1).unwrap();
    assert_eq!(
        out,
        [0i16, 0, 20, -20, 40, -40].map(i16::to_le_bytes).concat()
    );
}
