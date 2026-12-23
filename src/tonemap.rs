//! Limited-range BT.2020 non-constant luminance PQ or HLG to limited-range BT.709 SDR.
use std::io::{self, Read, Seek, Write};

fn nits(x: f64) -> f64 {
    let p = x.clamp(0., 1.).powf(32. / 2523.);
    10000. * ((p - 3424. / 4096.).max(0.) / (2413. / 128. - 2392. / 128. * p)).powf(16384. / 2610.)
}
fn transfer(v: f64) -> f64 {
    let x = v.clamp(0., 1.);
    if x < 0.018 {
        4.5 * x
    } else {
        1.099 * x.powf(0.45) - 0.099
    }
}
/// HLG signal to scene light, 0..=1.
fn scene(x: f64) -> f64 {
    let x = x.clamp(0., 1.);
    if x <= 0.5 {
        x * x / 3.
    } else {
        (((x - 0.55991073) / 0.17883277).exp() + 0.28466892) / 12.
    }
}
/// HLG system gamma for a 1,000 nit display: nits per unit of scene light at this luminance.
fn system_gain(luminance: f64) -> f64 {
    1000. * luminance.powf(0.2)
}
fn pixel(
    y: f64,
    u: f64,
    v: f64,
    light: &impl Fn([f64; 3]) -> [f64; 3],
    transfer: &impl Fn(f64) -> f64,
) -> [f64; 3] {
    let [r, g, b] = light([
        y + 1.4746 * v,
        y - 0.164553 * u - 0.571353 * v,
        y + 1.8814 * u,
    ]);
    // Luminance-based Reinhard curve, 100 nit reference. Convert linear primaries.
    let scale = 100. + 0.2627 * r + 0.678 * g + 0.0593 * b;
    let r709 = transfer((1.660491 * r - 0.587641 * g - 0.07285 * b) / scale);
    let g709 = transfer((-0.12455 * r + 1.1329 * g - 0.00835 * b) / scale);
    let b709 = transfer((-0.018151 * r - 0.100579 * g + 1.11873 * b) / scale);
    let y709 = 0.2126 * r709 + 0.7152 * g709 + 0.0722 * b709;
    [y709, (b709 - y709) / 1.8556, (r709 - y709) / 1.5748]
}
/// Splits the frame into horizontal bands, one per core.
fn map(
    w: usize,
    h: usize,
    src: &[u8],
    light: &(impl Fn([f64; 3]) -> [f64; 3] + Sync),
    transfer: &(impl Fn(f64) -> f64 + Sync),
) -> io::Result<Vec<u8>> {
    let n = w * h;
    if n == 0 || src.len() != 3 * n || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
        return Err(io::Error::other("expected 10-bit 4:2:0"));
    }
    let sample = |i: usize| f64::from(u16::from_le_bytes([src[i * 2], src[i * 2 + 1]]));
    let mut dst = vec![0; n + n / 2];
    let (luma, chroma) = dst.split_at_mut(n);
    let (cbs, crs) = chroma.split_at_mut(n / 4);
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let band = (h / 2).div_ceil(cores) * (w / 2);
    let bands = luma
        .chunks_mut(band * 4)
        .zip(cbs.chunks_mut(band).zip(crs.chunks_mut(band)));
    std::thread::scope(|scope| {
        for (index, (luma, (cbs, crs))) in bands.enumerate() {
            let first = index * band;
            std::thread::Builder::new().spawn_scoped(scope, move || {
                for (c, (cb, cr)) in cbs.iter_mut().zip(crs).enumerate() {
                    let base = c / (w / 2) * 2 * w + c % (w / 2) * 2;
                    let u = (sample(n + first + c) - 512.) / 896.;
                    let v = (sample(n + n / 4 + first + c) - 512.) / 896.;
                    let (mut b_sum, mut r_sum) = (0., 0.);
                    for i in [base, base + 1, base + w, base + w + 1] {
                        let code = sample(first * 4 + i);
                        let [y, b, r] = pixel((code - 64.) / 876., u, v, light, transfer);
                        luma[i] = (16. + 219. * y).round() as u8;
                        b_sum += b;
                        r_sum += r;
                    }
                    *cb = (128. + 56. * b_sum).round() as u8;
                    *cr = (128. + 56. * r_sum).round() as u8;
                }
            })?;
        }
        Ok::<_, io::Error>(())
    })?;
    Ok(dst)
}
/// Input must be limited-range BT.2020 PQ Main10. Output is planar yuv420p.
pub fn pq(input: impl Read + Seek, track: u32, mut out: impl Write) -> io::Result<()> {
    crate::mp4::software_hevc(input, track, true, |w, h, data| {
        out.write_all(&map(w, h, data, &|c| c.map(nits), &transfer)?)
    })
}

const TABLE: usize = 1 << 14;

/// A curve sampled over 0..=1.
struct Curve(Vec<f64>);
impl Curve {
    fn new(f: impl Fn(f64) -> f64) -> Self {
        let last = (TABLE - 1) as f64;
        Self((0..TABLE).map(|i| f(i as f64 / last)).collect())
    }
    fn at(&self, x: f64) -> f64 {
        self.0[(x.clamp(0., 1.) * (TABLE - 1) as f64 + 0.5) as usize]
    }
}

/// Converts 10-bit limited-range 4:2:0 frames to 8-bit SDR with tables instead of the exact
/// curves. Results stay within one code value of them.
pub(crate) struct Sdr {
    hdr: Option<(Curve, Option<Curve>)>,
    transfer: Curve,
}

impl Sdr {
    /// `characteristics` as in ISO 23091-2. Anything but PQ and HLG is already SDR.
    pub(crate) fn new(characteristics: u8) -> Self {
        Self {
            hdr: match characteristics {
                16 => Some((Curve::new(nits), None)),
                18 => Some((Curve::new(scene), Some(Curve::new(system_gain)))),
                _ => None,
            },
            transfer: Curve::new(transfer),
        }
    }

    pub(crate) fn convert(&self, w: usize, h: usize, src: &[u8]) -> io::Result<Vec<u8>> {
        let transfer = |v| self.transfer.at(v);
        match &self.hdr {
            None => Ok(src
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&v| ((u16::from_le_bytes(v) + 2) >> 2).min(255) as u8)
                .collect()),
            Some((curve, None)) => map(w, h, src, &|c| c.map(|v| curve.at(v)), &transfer),
            Some((curve, Some(gain))) => {
                let light = |c: [f64; 3]| {
                    let [r, g, b] = c.map(|v| curve.at(v));
                    let gain = gain.at(0.2627 * r + 0.678 * g + 0.0593 * b);
                    [r * gain, g * gain, b * gain]
                };
                map(w, h, src, &light, &transfer)
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pq_reference() {
        assert!((nits(0.5080784215) - 100.).abs() < 0.001);
        assert_eq!(nits(0.), 0.);
        let data: Vec<_> = [64u16, 300, 509, 940, 512, 512]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        let map = |data: &[u8]| map(2, 2, data, &|c| c.map(nits), &transfer);
        let s = map(&data).unwrap();
        assert_eq!(s[0], 16);
        assert!(s[..4].windows(2).all(|w| w[0] < w[1]));
        assert_eq!(&s[4..], &[128, 128]);
        assert!(map(&data[..10]).is_err());
    }

    #[test]
    fn hlg_reference() {
        // BT.2408: 75% HLG is 203 nits on a 1,000 nit display, full signal is its peak.
        let light = |x| scene(x) * system_gain(scene(x));
        assert!((light(0.75) - 203.).abs() < 1.);
        assert!((light(1.) - 1000.).abs() < 0.1);
        assert_eq!(light(0.), 0.);
    }

    #[test]
    fn tables_stay_within_one_code_of_the_curves() {
        let mut data = Vec::new();
        for y in (64..=940).step_by(4) {
            for (u, v) in [(512, 512), (400, 640), (700, 380), (300, 300)] {
                data.push([y, y + 1, y + 2, y + 3, u, v].map(u16::to_le_bytes));
            }
        }
        let exact_hlg = |c: [f64; 3]| {
            let c = c.map(scene);
            let gain = system_gain(0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2]);
            c.map(|v| v * gain)
        };
        let (pq, hlg) = (Sdr::new(16), Sdr::new(18));
        for block in data {
            let block = block.as_flattened();
            for (fast, exact) in [
                (
                    pq.convert(2, 2, block),
                    map(2, 2, block, &|c| c.map(nits), &transfer),
                ),
                (
                    hlg.convert(2, 2, block),
                    map(2, 2, block, &exact_hlg, &transfer),
                ),
            ] {
                for (a, b) in fast.unwrap().iter().zip(exact.unwrap()) {
                    assert!(a.abs_diff(b) <= 1, "{a} {b}");
                }
            }
        }
    }

    #[test]
    fn ten_bit_sdr_only_loses_precision() {
        let data: Vec<_> = [64u16, 940, 1023, 510, 512, 513]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        let out = Sdr::new(1).convert(2, 2, &data).unwrap();
        assert_eq!(out, [16, 235, 255, 128, 128, 128]);
    }
}
