#[cfg(test)]
mod tests {
    use super::super::*;
    use std::io::Cursor;

    // One temporal layer, profile 1, explicit compatibility, constraints and level.
    const FIRST: &[u8] = &[
        0, 0, 1, 0x40, 1, 0x80, 0, 0, 1, 0x42, 1, 1, 1, 0x12, 0x34, 0x56, 0x78, 0x11, 0x22, 0x33,
        0x44, 0x55, 0x66, 0x78, 0, 0, 1, 0x44, 1, 0x80, 0, 0, 1, 0x26, 1, 0x80,
    ];
    const NEXT: &[u8] = &[0, 0, 1, 2, 1, 0x80];

    #[test]
    fn writes_hvcc_and_sync_samples() {
        let mut output = Cursor::new(Vec::new());
        let mut mux = Muxer::new_hevc(&mut output, 320, 240, Rate { num: 25, den: 1 }).unwrap();
        mux.push_hevc(FIRST).unwrap();
        mux.push_hevc(NEXT).unwrap();
        mux.push_hevc(FIRST).unwrap();
        mux.finish().unwrap();
        let data = output.into_inner();
        assert!(data.windows(4).any(|v| v == b"hvc1"));
        let at = data.windows(4).position(|v| v == b"hvcC").unwrap() + 4;
        assert_eq!(
            &data[at..at + 13],
            &[
                1, 1, 0x12, 0x34, 0x56, 0x78, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x78
            ]
        );
        assert_eq!(data[at + 21], 0x0f);
        assert_eq!(data[at + 22], 3);
        let at = data.windows(4).position(|v| v == b"stss").unwrap() + 8;
        assert_eq!(&data[at..at + 12], &[0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 3]);
    }

    #[test]
    fn extracts_escaped_profile_fields() {
        let nal = [
            0x42, 1, 1, 1, 0x60, 0, 0, 3, 0, 0x90, 0, 0, 3, 0, 0, 3, 0, 0x78,
        ];
        let ptl = super::profile_tier_level(&nal).unwrap();
        assert_eq!(ptl.bytes, [1, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 0x78]);
        assert!(super::profile_tier_level(&[0x42, 1, 1, 0, 0, 3, 4]).is_err());
    }

    #[test]
    fn rejects_bad_units_without_mutating_state() {
        let mut mux =
            Muxer::new_hevc(Cursor::new(Vec::new()), 16, 16, Rate { num: 30, den: 1 }).unwrap();
        assert!(mux.push_hevc(NEXT).is_err());
        assert!(mux.push_hevc(&[0, 0, 1, 0x42]).is_err());
        assert!(mux.push_hevc(&[0, 0, 1, 0x42, 1, 1]).is_err());
        assert!(mux.push_hevc(&[FIRST, NEXT].concat()).is_err());
        mux.push_hevc(FIRST).unwrap();
        assert!(
            mux.push_hevc(&[0, 0, 1, 0x40, 1, 0x81, 0, 0, 1, 2, 1, 0x80])
                .is_err()
        );
        assert!(mux.push_hevc(&[0, 0, 1, 2, 0, 0x80]).is_err());
        mux.push_hevc(NEXT).unwrap();
        mux.finish().unwrap();
    }
}

use super::*;

#[derive(Clone, Default)]
pub(super) struct State {
    vps: Option<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    ptl: Option<Ptl>,
}

#[derive(Clone)]
struct Ptl {
    bytes: [u8; 12],
    layers: u8,
    nested: u8,
}

// SPS starts with a byte of VPS id, max_sub_layers_minus1 and temporal nesting,
// followed by the 96-bit general profile_tier_level. Remove EPBs first.
fn profile_tier_level(nal: &[u8]) -> io::Result<Ptl> {
    let mut rbsp = Vec::with_capacity(nal.len() - 2);
    let mut zeros = 0;
    let mut i = 2;
    while i < nal.len() {
        let byte = nal[i];
        if zeros >= 2 && byte == 3 {
            if nal.get(i + 1).is_none_or(|&next| next > 3) {
                return Err(invalid("invalid SPS emulation prevention byte"));
            }
            zeros = 0;
            i += 1;
            continue;
        }
        rbsp.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        i += 1;
    }
    if rbsp.len() < 13 {
        return Err(invalid("truncated SPS profile tier level"));
    }
    let layers = ((rbsp[0] >> 1) & 7) + 1;
    if layers > 7 {
        return Err(invalid("invalid SPS temporal layer count"));
    }
    if layers > 1 {
        let sublayers = usize::from(layers - 1);
        let flags = rbsp
            .get(13..15)
            .ok_or_else(|| invalid("truncated SPS sublayer flags"))?;
        let flags = u16::from_be_bytes([flags[0], flags[1]]);
        let mut needed = 16usize;
        for sublayer in 0..sublayers {
            if flags & (0x8000 >> (sublayer * 2)) != 0 {
                needed += 88;
            }
            if flags & (0x4000 >> (sublayer * 2)) != 0 {
                needed += 8;
            }
        }
        if rbsp.len() * 8 < 13 * 8 + needed {
            return Err(invalid("truncated SPS sublayer profile tier level"));
        }
    }
    let mut bytes = [0; 12];
    bytes.copy_from_slice(&rbsp[1..13]);
    Ok(Ptl {
        bytes,
        layers,
        nested: rbsp[0] & 1,
    })
}

impl State {
    pub(super) fn config(&self) -> Vec<u8> {
        let ptl = self.ptl.as_ref().expect("validated HEVC SPS");
        let mut out = vec![1];
        out.extend_from_slice(&ptl.bytes);
        // Unknown spatial segmentation and parallelism; Main 4:2:0, 8-bit.
        out.extend_from_slice(&[0xf0, 0, 0xfc, 0xfd, 0xf8, 0xf8, 0, 0]);
        out.push((ptl.layers << 3) | (ptl.nested << 2) | 3);
        out.push(3);
        for (kind, nal) in [(32, &self.vps), (33, &self.sps), (34, &self.pps)] {
            let nal = nal.as_ref().expect("validated HEVC parameter set");
            out.push(0x80 | kind);
            u16be(&mut out, 1);
            u16be(&mut out, nal.len() as u16);
            out.extend_from_slice(nal);
        }
        out
    }
}

impl<W: Write + Seek> Muxer<W> {
    pub(crate) fn new_hevc(output: W, width: u32, height: u32, fps: Rate) -> io::Result<Self> {
        Self::create(output, width, height, fps, true)
    }

    pub(crate) fn push_hevc(&mut self, annex_b: &[u8]) -> io::Result<()> {
        if self.poisoned {
            return Err(invalid("muxer output failed"));
        }
        if self.sizes.len() >= MAX_SAMPLES || annex_b.len() > MAX_SAMPLE {
            return Err(invalid("access unit exceeds limit"));
        }
        let mut state = self
            .hevc
            .clone()
            .ok_or_else(|| invalid("HEVC sample in AVC muxer"))?;
        let mut sample = Vec::new();
        let mut vcl = false;
        let mut sync = false;
        for nal in split_annex_b(annex_b)? {
            if nal.len() < 3 || nal[0] & 0x81 != 0 || nal[1] & 0xf8 != 0 || nal[1] & 7 == 0 {
                return Err(invalid("invalid or unsupported HEVC NAL header"));
            }
            let kind = (nal[0] >> 1) & 0x3f;
            if (32..=34).contains(&kind) {
                if vcl || nal.len() > u16::MAX as usize {
                    return Err(invalid("invalid HEVC parameter set"));
                }
                let slot = match kind {
                    32 => &mut state.vps,
                    33 => &mut state.sps,
                    _ => &mut state.pps,
                };
                if let Some(existing) = slot.as_ref() {
                    if existing.as_slice() != nal {
                        return Err(invalid("HEVC parameter set changed"));
                    }
                } else {
                    if kind == 33 {
                        state.ptl = Some(profile_tier_level(nal)?);
                    }
                    *slot = Some(nal.to_vec());
                }
                continue;
            }
            if kind <= 31 {
                if !matches!(kind, 0 | 1 | 16..=21) || vcl || nal[2] & 0x80 == 0 {
                    return Err(invalid("unsupported HEVC picture or multiple slices"));
                }
                if state.vps.is_none() || state.sps.is_none() || state.pps.is_none() {
                    return Err(invalid("picture requires VPS, SPS and PPS"));
                }
                vcl = true;
                sync = (16..=21).contains(&kind);
            } else if !matches!(kind, 35 | 39 | 40) {
                return Err(invalid("unsupported HEVC NAL type"));
            }
            let size = sample
                .len()
                .checked_add(4 + nal.len())
                .ok_or_else(|| invalid("sample size overflow"))?;
            if size > MAX_SAMPLE {
                return Err(invalid("sample exceeds limit"));
            }
            u32be(&mut sample, nal.len() as u32);
            sample.extend_from_slice(nal);
        }
        if !vcl || (self.sizes.is_empty() && !sync) {
            return Err(invalid(
                "access unit must contain one picture; first must be random access",
            ));
        }
        self.poisoned = true;
        self.output.write_all(&sample)?;
        self.poisoned = false;
        self.hevc = Some(state);
        self.sizes.push(sample.len() as u32);
        if sync {
            self.sync.push(self.sizes.len() as u32);
        }
        Ok(())
    }
}
