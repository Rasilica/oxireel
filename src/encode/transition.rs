//! One-frame rendezvous keeps memory independent of overlap duration.
use super::*;
use crate::mp4::demux::{native, timeline};
use std::{fs::File, io::BufReader, path::Path, sync::mpsc::sync_channel};

#[derive(Clone, Copy)]
pub enum Transition {
    Fade,
    WipeLeft,
    SlideRight,
}

fn invalid() -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        "expected unrotated clips of equal dimensions, frame rate and audio presence; overlap must fit both clips",
    )
}

fn composite(a: &mut [u8], b: &[u8], width: usize, step: usize, total: usize, effect: Transition) {
    if matches!(effect, Transition::Fade) {
        for (left, &right) in a.iter_mut().zip(b) {
            *left = ((usize::from(*left) * (total - step) + usize::from(right) * step + total / 2)
                / total) as u8;
        }
        return;
    }
    let luma = a.len() / 3 * 2;
    let cut = (width / 2 * step + total / 2) / total;
    for (start, end, stride, n) in [(0, luma, width, cut * 2), (luma, a.len(), width / 2, cut)] {
        for (x, y) in a[start..end]
            .chunks_mut(stride)
            .zip(b[start..end].chunks(stride))
        {
            match effect {
                Transition::WipeLeft => x[stride - n..].copy_from_slice(&y[stride - n..]),
                Transition::SlideRight => {
                    x.copy_within(..stride - n, n);
                    x[..n].copy_from_slice(&y[stride - n..]);
                }
                Transition::Fade => unreachable!(),
            }
        }
    }
}

/// Blend two compatible AVC clips. Duration rounds to the nearest whole frame.
pub fn transition(
    first: &Path,
    second: &Path,
    out: &Path,
    ms: u64,
    effect: Transition,
) -> io::Result<()> {
    let open = |path: &Path| -> io::Result<_> {
        let mut file = BufReader::new(File::open(path)?);
        if timeline::read(&mut file, None, true)?.rotation != 0 {
            return Err(invalid());
        }
        let (track, rate, count, audio) = native::inspect(&mut file)?;
        Ok((file, track, rate, count, audio.is_some()))
    };
    let (a, ta, rate, na, audio) = open(first)?;
    let (b, tb, rb, nb, other) = open(second)?;
    let d = u128::from(rate.den) * 1000;
    let overlap = (u128::from(ms) * u128::from(rate.num) + d / 2) / d;
    if ms > 60000
        || rate != rb
        || audio != other
        || overlap == 0
        || overlap >= u128::from(na.min(nb))
    {
        return Err(invalid());
    }
    let n = overlap as u32;
    crate::publish::publish(out, |partial| {
        let tmp = partial.with_file_name("video.mp4");
        let path = if audio { tmp.as_path() } else { partial };
        let mut writer = io::BufWriter::new(File::create_new(path)?);
        let mut session = None;
        let mut sink = Some(&mut writer);
        std::thread::scope(|scope| -> io::Result<()> {
            let (tx, rx) = sync_channel(0);
            let worker = std::thread::Builder::new().spawn_scoped(scope, move || {
                crate::decode::decode_frames(b, tb, |w, h, f| {
                    tx.send((w, h, f.to_vec()))
                        .map_err(|_| Error::other("transition cancelled"))
                })
            })?;
            let mut index = 0;
            let mut mixed = Vec::new();
            let result = crate::decode::decode_frames(a, ta, |w, h, f| {
                if session.is_none() {
                    session = Some(Session::new(
                        sink.take().ok_or_else(invalid)?,
                        w as u32,
                        h as u32,
                        rate,
                    )?);
                }
                let enc = session.as_mut().ok_or_else(invalid)?;
                index += 1;
                if index <= na - n {
                    return enc.push_frame(f, false);
                }
                let (bw, bh, frame) = rx.recv().map_err(|_| invalid())?;
                if (w, h) != (bw, bh) {
                    return Err(invalid());
                }
                mixed.clear();
                mixed.extend_from_slice(f);
                composite(
                    &mut mixed,
                    &frame,
                    w,
                    (index - (na - n)) as usize,
                    n as usize + 1,
                    effect,
                );
                enc.push_frame(&mixed, false)
            });
            result?;
            let enc = session.as_mut().ok_or_else(invalid)?;
            for (w, h, f) in rx {
                if (w, h) != (enc.width, enc.height) {
                    return Err(invalid());
                }
                enc.push_frame(&f, false)?;
            }
            worker
                .join()
                .map_err(|_| Error::other("transition decoder panicked"))??;
            if enc.frames != (na + nb - n) as usize {
                return Err(invalid());
            }
            Ok(())
        })?;
        session.ok_or_else(invalid)?.finish()?.finish()?;
        writer.flush()?;
        drop(writer);
        if audio {
            crate::audio::crossfade(
                &[first.to_owned(), second.to_owned()],
                &tmp,
                partial,
                rate,
                na,
                n,
            )?;
        }
        Ok(())
    })
}

#[test]
fn spatial_order() {
    let b = [10, 11, 12, 13, 10, 11, 12, 13, 110, 111, 210, 211];
    for (kind, row) in [
        (Transition::WipeLeft, [1, 2, 12, 13]),
        (Transition::SlideRight, [12, 13, 1, 2]),
    ] {
        let mut a = [1, 2, 3, 4, 1, 2, 3, 4, 101, 102, 201, 202];
        composite(&mut a, &b, 4, 1, 2, kind);
        assert_eq!(a[..4], row);
    }
}
