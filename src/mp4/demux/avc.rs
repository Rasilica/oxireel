//! Validated sample locations shared by sequential and parallel AVC readers.
use super::*;

pub(crate) struct AvcIndex {
    pub(crate) ranks: Vec<u32>,
    pub(crate) dimensions: (u16, u16),
    pub(super) locations: Vec<(u64, u32)>,
    pub(super) prefix: Vec<u8>,
    nal_width: usize,
}

pub(crate) fn avc_index(input: &mut (impl Read + Seek), track: u32) -> io::Result<AvcIndex> {
    let mut p = Parser { input, boxes: 0 };
    let (mdat, boxes, descriptions, handler) = track_tables(&mut p, track)?;
    if &handler != b"vide" || descriptions != 1 {
        return Err(invalid("expected a single AVC video description"));
    }
    let sd = unique(&boxes, b"stsd")?;
    let entries = p.children(sd.start + 8, sd.end)?;
    let entry = *entries
        .first()
        .ok_or_else(|| invalid("missing AVC entry"))?;
    if &entry.name != b"avc1" || entry.end - entry.start < 78 {
        return Err(invalid("expected avc1 sample entry"));
    }
    let dimensions = (
        u16::from_be_bytes(p.field::<2>(entry, 24)?),
        u16::from_be_bytes(p.field::<2>(entry, 26)?),
    );
    let children = p.extensions(entry.start + 78, entry.end)?;
    let config = unique(&children, b"avcC")?;
    let config_size = usize::try_from(config.end - config.start)
        .map_err(|_| invalid("AVC configuration too large"))?;
    if config_size > MAX_SAMPLE_BYTES {
        return Err(invalid("AVC configuration too large"));
    }
    let mut data = vec![0; config_size];
    p.input.seek(SeekFrom::Start(config.start))?;
    p.input.read_exact(&mut data)?;
    let (nal_width, prefix) = avc_config(&data)?;
    let layout = layout(&mut p, &boxes, descriptions)?;
    let ranks = timing::display_ranks(&mut p, &boxes, layout.samples)?;
    let mut locations = Vec::with_capacity(layout.samples as usize);
    walk(&mut p, mdat, layout, |_, pos, size| {
        if size == 0 || size as usize > MAX_SAMPLE_BYTES {
            return Err(invalid("invalid AVC sample size"));
        }
        locations.push((pos, size));
        Ok(())
    })?;
    Ok(AvcIndex {
        ranks,
        dimensions,
        locations,
        prefix,
        nal_width,
    })
}

impl AvcIndex {
    fn location(&self, index: usize) -> io::Result<(u64, u32)> {
        self.locations
            .get(index)
            .copied()
            .ok_or_else(|| invalid("AVC sample out of range"))
    }

    pub(crate) fn read(
        &self,
        input: &mut (impl Read + Seek),
        index: usize,
        restart: bool,
    ) -> io::Result<Vec<u8>> {
        let (pos, size) = self.location(index)?;
        input.seek(SeekFrom::Start(pos))?;
        if self.nal_width == 4 {
            let prefix_len = if restart { self.prefix.len() } else { 0 };
            let total = prefix_len
                .checked_add(size as usize)
                .ok_or_else(|| invalid("AVC sample too large"))?;
            let mut annex = Vec::with_capacity(total);
            if restart {
                annex.extend_from_slice(&self.prefix);
            }
            annex.resize(total, 0);
            let mut sample = &mut annex[prefix_len..];
            input.read_exact(sample)?;
            // A four-byte length field fits the Annex B start code exactly.
            while !sample.is_empty() {
                let len = sample_nal(sample, 4)?.len();
                sample[..4].copy_from_slice(&[0, 0, 0, 1]);
                sample = &mut sample[4 + len..];
            }
            return Ok(annex);
        }
        let mut sample = vec![0; size as usize];
        input.read_exact(&mut sample)?;
        let mut annex =
            Vec::with_capacity(sample.len() + if restart { self.prefix.len() } else { 0 });
        if restart {
            annex.extend_from_slice(&self.prefix);
        }
        append_nals(&sample, self.nal_width, &mut annex)?;
        Ok(annex)
    }

    // This is only a scheduling hint. Validate every full sample at decode time.
    pub(crate) fn is_idr(&self, input: &mut (impl Read + Seek), index: usize) -> io::Result<bool> {
        is_key(
            input,
            self.location(index)?,
            self.nal_width,
            |header| match header & 31 {
                1 => Some(false),
                5 => Some(true),
                _ => None,
            },
        )
    }

    /// Last IDR from which the picture with display rank `first` can be decoded.
    pub(crate) fn restart(
        &self,
        input: &mut (impl Read + Seek),
        first: usize,
    ) -> io::Result<usize> {
        restart(&self.ranks, first, |i| {
            Ok(self.ranks[i] as usize == i && self.is_idr(input, i)?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn index(sample: &[u8], width: usize) -> AvcIndex {
        AvcIndex {
            ranks: vec![0],
            dimensions: (1, 1),
            locations: vec![(0, sample.len() as u32)],
            prefix: vec![0, 0, 0, 1, 0x67, 0x42],
            nal_width: width,
        }
    }

    #[test]
    fn read_matches_append_nals_for_multiple_nals_and_restart() {
        let sample = [0, 0, 0, 2, 0x65, 0xaa, 0, 0, 0, 3, 0x06, 0xbb, 0xcc];
        let index = index(&sample, 4);
        for restart in [false, true] {
            let mut expected = if restart {
                index.prefix.clone()
            } else {
                vec![]
            };
            append_nals(&sample, 4, &mut expected).unwrap();
            assert_eq!(
                index.read(&mut Cursor::new(sample), 0, restart).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn read_rejects_invalid_four_byte_nals_like_append_nals() {
        let cases: &[&[u8]] = &[
            &[0, 0, 0, 0],
            &[0, 0, 0],
            &[0, 0, 0, 2, 0x65],
            &[0, 0, 0, 1, 0x67],
            &[0, 0, 0, 4, 0x65, 0, 0, 1],
            &[0, 0, 0, 1, 0x80],
        ];
        for sample in cases {
            assert!(append_nals(sample, 4, &mut vec![]).is_err());
            assert!(
                index(sample, 4)
                    .read(&mut Cursor::new(sample), 0, true)
                    .is_err()
            );
        }
    }

    #[test]
    fn read_preserves_short_length_fallback() {
        for (width, sample) in [(1, vec![2, 0x65, 0xaa]), (2, vec![0, 2, 0x65, 0xaa])] {
            let mut expected = Vec::new();
            append_nals(&sample, width, &mut expected).unwrap();
            assert_eq!(
                index(&sample, width)
                    .read(&mut Cursor::new(&sample), 0, false)
                    .unwrap(),
                expected
            );
        }
    }
}
