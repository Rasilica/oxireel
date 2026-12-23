//! Native HEVC decoding to tightly packed planar YUV 4:2:0.
use std::io::{self, Write};
use std::path::Path;
#[cfg(any(test, target_os = "macos"))]
fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
// Validate every layout before writing anything. Plane lengths include row padding.
#[cfg(any(test, target_os = "macos"))]
#[allow(clippy::too_many_arguments)] // Mirrors the two planes and strides from CoreVideo.
fn write_frame(
    out: &mut impl Write,
    width: usize,
    height: usize,
    y_stride: usize,
    uv_stride: usize,
    y: &[u8],
    uv: &[u8],
    ten: bool,
) -> io::Result<()> {
    if width == 0
        || height == 0
        || width > 4096
        || height > 4096
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
        || width * height > 8_294_400
    {
        return Err(invalid("invalid HEVC frame dimensions"));
    }
    let unit = if ten { 2 } else { 1 };
    let row = width * unit;
    if y_stride < row || uv_stride < row || y_stride > 65_536 || uv_stride > 65_536 {
        return Err(invalid("invalid HEVC plane stride"));
    }
    let need_y = (height - 1) * y_stride + row;
    let need_uv = (height / 2 - 1) * uv_stride + row;
    if y.len() < need_y || uv.len() < need_uv {
        return Err(invalid("short HEVC pixel plane"));
    }
    let mut frame = Vec::new();
    frame
        .try_reserve_exact(width * height * 3 / 2 * unit)
        .map_err(|_| io::Error::new(io::ErrorKind::OutOfMemory, "HEVC frame allocation failed"))?;
    let mut append = |bytes: &[u8]| {
        if ten {
            let value = u16::from_le_bytes([bytes[0], bytes[1]]) >> 6;
            frame.extend_from_slice(&value.to_le_bytes());
        } else {
            frame.push(bytes[0]);
        }
    };
    for row_index in 0..height {
        let row = &y[row_index * y_stride..][..row];
        for sample in row.chunks_exact(unit) {
            append(sample);
        }
    }
    for component in 0..2 {
        for row_index in 0..height / 2 {
            let row = &uv[row_index * uv_stride..][..row];
            for pair in row.chunks_exact(unit * 2) {
                append(&pair[component * unit..][..unit]);
            }
        }
    }
    out.write_all(&frame)
}
/// Decode the first HEVC track to display-ordered yuv420p or yuv420p10le.
/// Frames retain encoded orientation; a failed decode can leave frames in `output`.
pub fn decode(input: &Path, output: impl Write, ten: bool) -> io::Result<()> {
    platform::decode(input, output, ten)
}
#[cfg(not(target_os = "macos"))]
mod platform {
    use std::io::{self, Write};
    use std::path::Path;
    pub(super) fn decode(_: &Path, _: impl Write, _: bool) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "native HEVC decoding requires macOS",
        ))
    }
}
#[cfg(target_os = "macos")]
mod platform {
    use super::{invalid, write_frame};
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::io::{self, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::path::Path;
    use std::slice;
    type Callback = unsafe extern "C" fn(
        *mut c_void,
        usize,
        usize,
        usize,
        usize,
        *const u8,
        usize,
        *const u8,
        usize,
    ) -> c_int;
    unsafe extern "C" {
        fn ff_hevc_decode(
            input: *const c_char,
            ten: c_int,
            callback: Callback,
            context: *mut c_void,
            error: *mut c_char,
            capacity: usize,
        ) -> c_int;
    }
    struct State<W> {
        output: W,
        ten: bool,
        error: Option<io::Error>,
        size: Option<(usize, usize)>,
    }
    unsafe extern "C" fn frame<W: Write>(
        context: *mut c_void,
        w: usize,
        h: usize,
        ys: usize,
        uvs: usize,
        y: *const u8,
        yn: usize,
        uv: *const u8,
        uvn: usize,
    ) -> c_int {
        // The bridge calls synchronously with a live State and locked CoreVideo planes.
        let state = unsafe { &mut *context.cast::<State<W>>() };
        let result = catch_unwind(AssertUnwindSafe(|| {
            if y.is_null() || uv.is_null() || yn > isize::MAX as usize || uvn > isize::MAX as usize
            {
                return Err(invalid("invalid HEVC plane pointer"));
            }
            if state.size.is_some_and(|size| size != (w, h)) {
                return Err(invalid("HEVC frame dimensions changed"));
            }
            state.size = Some((w, h));
            // SAFETY: the native bridge supplies lengths within the locked plane allocations.
            let (y, uv) = unsafe { (slice::from_raw_parts(y, yn), slice::from_raw_parts(uv, uvn)) };
            write_frame(&mut state.output, w, h, ys, uvs, y, uv, state.ten)
        }));
        match result {
            Ok(Ok(())) => 0,
            Ok(Err(error)) => {
                state.error = Some(error);
                1
            }
            Err(_) => {
                state.error = Some(io::Error::other("panic while writing HEVC frame"));
                1
            }
        }
    }
    pub(super) fn decode<W: Write>(input: &Path, output: W, ten: bool) -> io::Result<()> {
        if !std::fs::metadata(input)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "input is not a file",
            ));
        }
        let path = CString::new(input.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
        let mut state = State {
            output,
            ten,
            error: None,
            size: None,
        };
        let mut message = [0u8; 512];
        // SAFETY: all pointers remain valid for this synchronous call; callback catches unwinding.
        let status = unsafe {
            ff_hevc_decode(
                path.as_ptr(),
                i32::from(ten),
                frame::<W>,
                (&mut state as *mut State<W>).cast(),
                message.as_mut_ptr().cast(),
                message.len(),
            )
        };
        if let Some(error) = state.error {
            return Err(error);
        }
        if status == 0 {
            return Ok(());
        }
        let description = CStr::from_bytes_until_nul(&message)
            .ok()
            .and_then(|s| s.to_str().ok())
            .filter(|s| !s.is_empty())
            .unwrap_or("native HEVC decode failed");
        let kind = match status {
            1 => io::ErrorKind::Unsupported,
            3 => io::ErrorKind::InvalidData,
            _ => io::ErrorKind::Other,
        };
        Err(io::Error::new(kind, description.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, ErrorKind, Write};
    #[test]
    fn nv12_strides_and_chroma_are_planar() {
        let y = [1, 2, 3, 4, 99, 99, 5, 6, 7, 8, 99, 99];
        let uv = [9, 10, 11, 12, 99, 99];
        let mut out = Vec::new();
        write_frame(&mut out, 4, 2, 6, 6, &y, &uv, false).unwrap();
        assert_eq!(out, [1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 10, 12]);
    }
    #[test]
    fn p010_converts_to_little_endian_ten_bit_planar() {
        let y: Vec<u8> = [0u16, 1, 512, 1023]
            .into_iter()
            .flat_map(|v| (v << 6).to_le_bytes())
            .collect();
        let uv: Vec<u8> = [123u16, 987]
            .into_iter()
            .flat_map(|v| (v << 6).to_le_bytes())
            .collect();
        let mut out = Vec::new();
        write_frame(&mut out, 2, 2, 4, 4, &y, &uv, true).unwrap();
        let expected: Vec<u8> = [0u16, 1, 512, 1023, 123, 987]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(out, expected);
    }
    #[test]
    fn rejects_bad_dimensions_strides_and_short_planes() {
        let mut out = Vec::new();
        for (w, h, ys, uvs) in [
            (0, 2, 4, 4),
            (3, 2, 4, 4),
            (4098, 2, 4098, 4098),
            (4096, 2026, 4096, 4096),
            (4, 2, 3, 4),
            (4, 2, 4, 3),
        ] {
            assert_eq!(
                write_frame(&mut out, w, h, ys, uvs, &[], &[], false)
                    .unwrap_err()
                    .kind(),
                ErrorKind::InvalidData
            );
        }
        assert_eq!(
            write_frame(&mut out, 4, 2, 4, 4, &[0; 7], &[0; 4], false)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidData
        );
        assert_eq!(
            write_frame(&mut out, 4, 2, 4, 4, &[0; 8], &[0; 3], false)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidData
        );
        assert!(out.is_empty());
    }
    #[test]
    fn propagates_writer_errors() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(ErrorKind::BrokenPipe, "closed"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        assert_eq!(
            write_frame(&mut Broken, 2, 2, 2, 2, &[0; 4], &[0; 2], false)
                .unwrap_err()
                .kind(),
            ErrorKind::BrokenPipe
        );
    }
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn non_macos_is_unsupported() {
        assert_eq!(
            decode(std::path::Path::new("missing.mp4"), Vec::new(), false)
                .unwrap_err()
                .kind(),
            ErrorKind::Unsupported
        );
    }
}
