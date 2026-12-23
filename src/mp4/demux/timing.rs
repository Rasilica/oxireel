use super::*;

pub(super) fn display_ranks<R: Read + Seek>(
    p: &mut Parser<R>,
    boxes: &[Atom],
    samples: u32,
) -> io::Result<Vec<u32>> {
    let times = presentation(p, boxes, samples)?;
    let mut order: Vec<usize> = (0..times.len()).collect();
    order.sort_unstable_by_key(|&i| (times[i], i));
    let mut ranks = vec![0; times.len()];
    for (rank, index) in order.into_iter().enumerate() {
        ranks[index] = rank as u32;
    }
    Ok(ranks)
}
pub(super) fn presentation<R: Read + Seek>(
    p: &mut Parser<R>,
    boxes: &[Atom],
    samples: u32,
) -> io::Result<Vec<i64>> {
    let stts = unique(boxes, b"stts")?;
    let mut times = vec![0i64; samples as usize];
    let mut dts = 0i64;
    let mut index = 0usize;
    for (count, delta) in runs(p, stts, false)? {
        // Some writers leave the unknown duration of the last sample at zero.
        let open_end = delta == 0 && count == 1 && index + 1 == times.len();
        if count == 0 || (delta == 0 && !open_end) || count as usize > times.len() - index {
            return Err(invalid("invalid decoding time runs"));
        }
        for time in &mut times[index..index + count as usize] {
            *time = dts;
            dts = dts
                .checked_add(delta)
                .ok_or_else(|| invalid("decoding time overflow"))?;
        }
        index += count as usize;
    }
    if index != times.len() {
        return Err(invalid("decoding time count mismatch"));
    }
    let ctts: Vec<_> = boxes
        .iter()
        .filter(|a| &a.name == b"ctts")
        .copied()
        .collect();
    if ctts.len() > 1 {
        return Err(invalid("duplicate composition time table"));
    }
    if let Some(&ctts) = ctts.first() {
        index = 0;
        for (count, offset) in runs(p, ctts, true)? {
            if count == 0 || count as usize > times.len() - index {
                return Err(invalid("invalid composition time runs"));
            }
            for time in &mut times[index..index + count as usize] {
                *time = time
                    .checked_add(offset)
                    .ok_or_else(|| invalid("composition time overflow"))?;
            }
            index += count as usize;
        }
        if index != times.len() {
            return Err(invalid("composition time count mismatch"));
        }
    }
    Ok(times)
}

pub(super) fn runs<R: Read + Seek>(
    p: &mut Parser<R>,
    atom: Atom,
    composition: bool,
) -> io::Result<Vec<(u32, i64)>> {
    let header = p.field::<4>(atom, 0)?;
    if header[1..] != [0, 0, 0]
        || (!composition && header[0] != 0)
        || (composition && header[0] > 1)
    {
        return Err(invalid("unsupported timing table version"));
    }
    let count = word(p, atom, 4)?;
    if count > MAX_SAMPLES || 8 + u64::from(count) * 8 != atom.end - atom.start {
        return Err(invalid("invalid timing table size"));
    }
    let mut result = Vec::with_capacity(count as usize);
    for i in 0..count {
        let base = 8 + u64::from(i) * 8;
        let value = word(p, atom, base + 4)?;
        let value = if composition && header[0] == 1 {
            i64::from(value as i32)
        } else {
            i64::from(value)
        };
        result.push((word(p, atom, base)?, value));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn box_data(name: &[u8; 4], version: u8, entries: &[(u32, u32)]) -> Vec<u8> {
        let mut out = ((16 + entries.len() * 8) as u32).to_be_bytes().to_vec();
        out.extend(name);
        out.extend([version, 0, 0, 0]);
        out.extend((entries.len() as u32).to_be_bytes());
        for (count, value) in entries {
            out.extend(count.to_be_bytes());
            out.extend(value.to_be_bytes());
        }
        out
    }

    fn ranks(
        stts: &[(u32, u32)],
        ctts: Option<(u8, &[(u32, u32)])>,
        count: u32,
    ) -> io::Result<Vec<u32>> {
        let mut bytes = box_data(b"stts", 0, stts);
        if let Some((v, entries)) = ctts {
            bytes.extend(box_data(b"ctts", v, entries));
        }
        let end = bytes.len() as u64;
        let mut p = Parser {
            input: Cursor::new(bytes),
            boxes: 0,
        };
        let boxes = p.children(0, end)?;
        display_ranks(&mut p, &boxes, count)
    }

    #[test]
    fn sorts_presentation_times_stably_and_handles_signed_offsets() {
        assert_eq!(
            ranks(
                &[(4, 10)],
                Some((1, &[(1, 0), (1, 20), (1, (-10i32) as u32), (1, 0)])),
                4
            )
            .unwrap(),
            [0, 2, 1, 3]
        );
        assert_eq!(
            ranks(&[(3, 10)], Some((0, &[(1, 10), (1, 0), (1, 0)])), 3).unwrap(),
            [0, 1, 2]
        );
        assert_eq!(ranks(&[(3, 10)], None, 3).unwrap(), [0, 1, 2]);
    }

    #[test]
    fn rejects_invalid_runs_and_versions() {
        assert!(ranks(&[(2, 10)], None, 3).is_err());
        assert!(ranks(&[(0, 10), (3, 10)], None, 3).is_err());
        assert!(ranks(&[(3, 0)], None, 3).is_err());
        assert!(ranks(&[(3, 10)], Some((2, &[(3, 0)])), 3).is_err());
        assert!(ranks(&[(3, 10)], Some((1, &[(4, 0)])), 3).is_err());
    }
}
