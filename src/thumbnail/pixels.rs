//! YUV420p(limited range, BT.601) 프레임을 시계 방향으로 회전한 packed RGB8로 변환한다.

use std::io;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_string())
}

fn clamp8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

fn yuv_to_rgb(y: u8, u: u8, v: u8) -> [u8; 3] {
    let c = 298 * (i32::from(y) - 16);
    let d = i32::from(u) - 128;
    let e = i32::from(v) - 128;
    [
        clamp8((c + 409 * e + 128) >> 8),
        clamp8((c - 100 * d - 208 * e + 128) >> 8),
        clamp8((c + 516 * d + 128) >> 8),
    ]
}

/// `frame`은 Y, U, V 평면이 이어진 `w * h * 3 / 2` 바이트여야 한다.
/// 반환값은 회전이 반영된 `(너비, 높이, RGB8)`이다.
pub(super) fn rgb(
    w: usize,
    h: usize,
    frame: &[u8],
    rotation: u32,
) -> io::Result<(u32, u32, Vec<u8>)> {
    if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
        return Err(invalid("frame dimensions must be non-zero and even"));
    }
    if !matches!(rotation, 0 | 90 | 180 | 270) {
        return Err(invalid("rotation must be 0, 90, 180 or 270"));
    }
    let luma = w
        .checked_mul(h)
        .ok_or_else(|| invalid("frame dimensions overflow"))?;
    let chroma = luma / 4;
    if luma > 8_294_400 || frame.len() != luma + 2 * chroma {
        return Err(invalid("frame length does not match dimensions"));
    }
    let landscape = rotation.is_multiple_of(180);
    let out_w = u32::try_from(if landscape { w } else { h })
        .map_err(|_| invalid("frame dimensions too large"))?;
    let out_h = u32::try_from(if landscape { h } else { w })
        .map_err(|_| invalid("frame dimensions too large"))?;

    let (y_plane, rest) = frame.split_at(luma);
    let (u_plane, v_plane) = rest.split_at(chroma);
    let (ow, oh) = (out_w as usize, out_h as usize);
    let mut out = Vec::with_capacity(ow * oh * 3);
    for oy in 0..oh {
        for ox in 0..ow {
            // 시계 방향 회전: 출력 좌표에서 원본 좌표를 역산한다.
            let (x, y) = match rotation {
                0 => (ox, oy),
                90 => (oy, h - 1 - ox),
                180 => (w - 1 - ox, h - 1 - oy),
                _ => (w - 1 - oy, ox),
            };
            let ci = (y / 2) * (w / 2) + x / 2;
            out.extend_from_slice(&yuv_to_rgb(y_plane[y * w + x], u_plane[ci], v_plane[ci]));
        }
    }
    Ok((out_w, out_h, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(w: usize, h: usize, y: u8, u: u8, v: u8) -> Vec<u8> {
        let mut f = vec![y; w * h];
        f.extend(vec![u; w * h / 4]);
        f.extend(vec![v; w * h / 4]);
        f
    }

    fn pixel(buf: &[u8], width: u32, x: usize, y: usize) -> [u8; 3] {
        let i = (y * width as usize + x) * 3;
        [buf[i], buf[i + 1], buf[i + 2]]
    }

    #[test]
    fn black_frame_is_black() {
        let (w, h, px) = rgb(2, 2, &flat(2, 2, 16, 128, 128), 0).unwrap();
        assert_eq!((w, h), (2, 2));
        assert!(px.iter().all(|&b| b == 0));
    }

    #[test]
    fn white_frame_is_white() {
        let (_, _, px) = rgb(2, 2, &flat(2, 2, 235, 128, 128), 0).unwrap();
        assert_eq!(px.len(), 12);
        assert!(px.iter().all(|&b| b == 255));
    }

    #[test]
    fn saturated_red_is_red() {
        let (_, _, px) = rgb(2, 2, &flat(2, 2, 81, 90, 240), 0).unwrap();
        for p in px.chunks(3) {
            assert_eq!(p, [255, 0, 0]);
        }
    }

    // 4x2 프레임에서 좌상단만 흰색이고 나머지는 검은색이다.
    fn corner_frame() -> Vec<u8> {
        let mut f = flat(4, 2, 16, 128, 128);
        f[0] = 235;
        f
    }

    fn white_at(buf: &[u8], width: u32, height: u32) -> Vec<(usize, usize)> {
        (0..height as usize)
            .flat_map(|y| (0..width as usize).map(move |x| (x, y)))
            .filter(|&(x, y)| pixel(buf, width, x, y) == [255, 255, 255])
            .collect()
    }

    #[test]
    fn rotation_moves_top_left_clockwise() {
        let cases = [
            (0, (4, 2), (0, 0)),
            (90, (2, 4), (1, 0)),
            (180, (4, 2), (3, 1)),
            (270, (2, 4), (0, 3)),
        ];
        for (rotation, dims, at) in cases {
            let (w, h, px) = rgb(4, 2, &corner_frame(), rotation).unwrap();
            assert_eq!((w, h), dims, "rotation {rotation}");
            assert_eq!(white_at(&px, w, h), vec![at], "rotation {rotation}");
        }
    }

    #[test]
    fn rejects_invalid_input() {
        let ok = flat(2, 2, 16, 128, 128);
        assert!(rgb(2, 2, &ok[..ok.len() - 1], 0).is_err());
        assert!(rgb(2, 2, &ok, 45).is_err());
        assert!(rgb(0, 2, &[], 0).is_err());
        assert!(rgb(3, 2, &[0; 9], 0).is_err());
        assert!(rgb(2, 3, &[0; 9], 0).is_err());
        assert!(rgb(usize::MAX - 1, 2, &ok, 0).is_err());
        let err = rgb(2, 2, &ok, 1).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
