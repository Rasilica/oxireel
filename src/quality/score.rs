use nanocodec::{Picture, PlaneIndex, common::ChromaFormat};
use std::io::{self, Error, ErrorKind};

pub(super) fn squared_error(pic: &Picture, data: &[u8]) -> io::Result<u64> {
    if pic.chroma_format() != ChromaFormat::Yuv420 || data.len() != pic.packed_frame_len() {
        return Err(Error::from(ErrorKind::InvalidInput));
    }

    let mut offset = 0;
    let mut error = 0u64;
    for index in PlaneIndex::ALL {
        let view = pic.plane(index).view();
        for y in 0..view.height() {
            let row = view.row(y);
            let end = offset + row.len();
            // The decoder limits input to 16 megapixels. Even 120 full
            // I420 frames at maximum sample error fit comfortably in u64.
            error += row_squared_error(row, &data[offset..end]);
            offset = end;
        }
    }
    Ok(error)
}

fn row_squared_error(a: &[u8], b: &[u8]) -> u64 {
    // 65,535 * 255^2 fits in u32; widen each chunk before accumulating.
    const CHUNK_SAMPLES: usize = 65_535;
    a.chunks(CHUNK_SAMPLES)
        .zip(b.chunks(CHUNK_SAMPLES))
        .map(|(a, b)| {
            u64::from(
                a.iter()
                    .zip(b)
                    .map(|(&a, &b)| {
                        let delta = u32::from(a.abs_diff(b));
                        delta * delta
                    })
                    .sum::<u32>(),
            )
        })
        .sum()
}

pub(super) fn best(scores: &[(usize, u64)]) -> usize {
    let Some(&(_, baseline)) = scores.first() else {
        return 0;
    };
    let mut best = 0;
    for (index, &(bytes, error)) in scores.iter().enumerate().skip(1) {
        if bytes < scores[best].0 && u128::from(error) * 1000 <= u128::from(baseline) * 1023 {
            best = index;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::{best, row_squared_error, squared_error};
    use nanocodec::{Picture, PlaneIndex, common::ChromaFormat};

    #[test]
    fn row_squared_error_handles_max_deltas_across_chunk_boundary() {
        let mut a = vec![0; 65_535 + 7];
        let mut b = vec![255; a.len()];
        // Exercise both subtraction directions on either side of the boundary.
        a[65_534..].fill(255);
        b[65_534..].fill(0);
        assert_eq!(row_squared_error(&a, &b), a.len() as u64 * 255 * 255);
    }

    #[test]
    fn squared_error_counts_visible_i420_samples() {
        let mut pic = Picture::new(3, 3, 8).unwrap();
        for (index, value) in PlaneIndex::ALL.into_iter().zip([1, 2, 3]) {
            let mut plane = pic.plane_mut(index).view_mut();
            for row in 0..plane.height() {
                plane.row_mut(row).fill(value);
            }
        }
        assert_eq!(squared_error(&pic, &[0; 17]).unwrap(), 61);
        let mut packed = [0; 17];
        packed[..9].fill(1);
        packed[9..13].fill(2);
        packed[13..].fill(3);
        assert_eq!(squared_error(&pic, &packed).unwrap(), 0);
        packed[0] = 255;
        packed[9] = 0;
        packed[16] = 4;
        assert_eq!(squared_error(&pic, &packed).unwrap(), 254 * 254 + 4 + 1);
    }

    #[test]
    fn rejects_wrong_size_and_chroma_format() {
        let pic = Picture::new(3, 3, 0).unwrap();
        assert!(squared_error(&pic, &[0; 16]).is_err());
        assert!(squared_error(&pic, &[0; 18]).is_err());
        let pic = Picture::with_format(1, 1, ChromaFormat::Yuv444, 0).unwrap();
        assert!(squared_error(&pic, &[0; 3]).is_err());
    }

    #[test]
    fn best_uses_baseline_threshold_and_strictly_smaller_size() {
        assert_eq!(best(&[]), 0);
        assert_eq!(best(&[(100, 1000), (90, 1023), (80, 1024)]), 1);
        assert_eq!(best(&[(100, 1000), (90, 1023), (80, 1040)]), 1);
        assert_eq!(best(&[(100, 1000), (100, 0), (101, 0)]), 0);
        assert_eq!(best(&[(100, 1000), (80, 900), (80, 0)]), 1);
        assert_eq!(best(&[(100, 1000), (90, 900), (80, 1023)]), 2);
    }

    #[test]
    fn best_handles_zero_and_large_errors() {
        assert_eq!(best(&[(100, 0), (80, 1), (90, 0)]), 2);
        assert_eq!(best(&[(100, 0), (80, 1)]), 0);
        assert_eq!(best(&[(100, u64::MAX), (80, u64::MAX)]), 1);
        assert_eq!(best(&[(100, u64::MAX / 2), (80, u64::MAX)]), 0);
    }
}
