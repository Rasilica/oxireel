//! Byte inversion, brightness/contrast, and YUV420p resizing on the GPU. No CPU fallback.
use std::io::{self, Error, ErrorKind};

/// Covers the largest BMP accepted by `crate::bmp` (48 MiB) and fits the kernel's 32-bit index.
const MAX_BYTES: usize = 1 << 26;

/// Inverts every byte in place. On error the input is left unchanged.
pub fn invert(bytes: &mut [u8]) -> io::Result<()> {
    if bytes.len() > MAX_BYTES {
        return Err(too_large());
    }
    platform::dispatch(bytes)
}

const MAX_BRIGHTNESS: i32 = 255;
const MAX_CONTRAST: u32 = 300;

/// Sets each luma byte to `clamp((x - 128) * contrast / 100 + 128 + brightness, 0, 255)`, with
/// the division truncating toward zero. `brightness` is -255..=255 and `contrast` is 0..=300.
/// On error the input is left unchanged.
pub fn adjust(bytes: &mut [u8], brightness: i32, contrast: u32) -> io::Result<()> {
    if !(-MAX_BRIGHTNESS..=MAX_BRIGHTNESS).contains(&brightness) || contrast > MAX_CONTRAST {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "brightness must be -255..=255 and contrast 0..=300",
        ));
    }
    if bytes.len() > MAX_BYTES {
        return Err(too_large());
    }
    platform::adjust(bytes, brightness, contrast)
}

/// Resizes a stream of raw planar YUV420p frames with pixel-center bilinear sampling.
/// Dimensions must be even, in 2..=8192, and at most 33,554,432 pixels per frame.
pub fn resize(
    input: impl io::Read,
    output: impl io::Write,
    sw: u32,
    sh: u32,
    dw: u32,
    dh: u32,
) -> io::Result<()> {
    for (w, h) in [(sw, sh), (dw, dh)] {
        if !(2..=8192).contains(&w)
            || !(2..=8192).contains(&h)
            || w % 2 != 0
            || h % 2 != 0
            || u64::from(w) * u64::from(h) > 33_554_432
        {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "invalid YUV420 dimensions",
            ));
        }
    }
    platform::resize(input, output, sw, sh, dw, dh)
}

fn too_large() -> Error {
    Error::new(ErrorKind::InvalidInput, "input too large for GPU")
}

pub use platform::Frame;

#[cfg(target_os = "macos")]
mod platform {
    use super::{MAX_BYTES, too_large};
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::io::{self, Error, ErrorKind};
    use std::ptr::{self, NonNull};

    // Must match the status codes in metal.m.
    const OK: c_int = 0;
    const NO_DEVICE: c_int = 1;
    const ERROR_BYTES: usize = 256;

    unsafe extern "C" {
        fn ff_metal_invert(
            bytes: *mut u8,
            length: usize,
            error: *mut c_char,
            capacity: usize,
        ) -> c_int;
        fn ff_metal_adjust(
            bytes: *mut u8,
            length: usize,
            brightness: i32,
            contrast: i32,
            error: *mut c_char,
            capacity: usize,
        ) -> c_int;
        fn ff_metal_frame_new(
            length: usize,
            frame: *mut *mut c_void,
            contents: *mut *mut u8,
            error: *mut c_char,
            capacity: usize,
        ) -> c_int;
        fn ff_metal_frame_invert(frame: *mut c_void, error: *mut c_char, capacity: usize) -> c_int;
        fn ff_metal_frame_free(frame: *mut c_void);
        fn ff_metal_resize(
            source: *mut c_void,
            dest: *mut c_void,
            sw: u32,
            sh: u32,
            dw: u32,
            dh: u32,
            error: *mut c_char,
            capacity: usize,
        ) -> c_int;
    }

    fn check(status: c_int, error: &[u8]) -> io::Result<()> {
        if status == OK {
            return Ok(());
        }
        let kind = if status == NO_DEVICE {
            ErrorKind::Unsupported
        } else {
            ErrorKind::Other
        };
        let message = CStr::from_bytes_until_nul(error)
            .map(|message| message.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "Metal failed".into());
        Err(Error::new(kind, message))
    }

    fn read_frame(input: &mut impl io::Read, bytes: &mut [u8]) -> io::Result<bool> {
        loop {
            match input.read(&mut bytes[..1]) {
                Ok(0) => return Ok(false),
                Ok(_) => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        input.read_exact(&mut bytes[1..])?;
        Ok(true)
    }

    pub(super) fn resize(
        mut input: impl io::Read,
        mut output: impl io::Write,
        sw: u32,
        sh: u32,
        dw: u32,
        dh: u32,
    ) -> io::Result<()> {
        let source_size = (sw as usize) * (sh as usize) * 3 / 2;
        let dest_size = (dw as usize) * (dh as usize) * 3 / 2;
        let mut first = vec![0; source_size];
        if !read_frame(&mut input, &mut first)? {
            return Err(Error::new(ErrorKind::UnexpectedEof, "empty YUV420 stream"));
        }
        let mut source = Frame::new(source_size)?;
        let mut dest = Frame::new(dest_size)?;
        source.bytes_mut().copy_from_slice(&first);
        drop(first);
        loop {
            let mut error = [0u8; ERROR_BYTES];
            // SAFETY: both frames are live, sized for the validated dimensions, and
            // the bridge waits for GPU completion before returning.
            let status = unsafe {
                ff_metal_resize(
                    source.handle.as_ptr(),
                    dest.handle.as_ptr(),
                    sw,
                    sh,
                    dw,
                    dh,
                    error.as_mut_ptr().cast(),
                    error.len(),
                )
            };
            check(status, &error)?;
            output.write_all(dest.bytes_mut())?;
            if !read_frame(&mut input, source.bytes_mut())? {
                break;
            }
        }
        Ok(())
    }

    pub(super) fn dispatch(bytes: &mut [u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut error = [0u8; ERROR_BYTES];
        // SAFETY: both pointers are valid for writes of the lengths passed with them, and the
        // bridge keeps neither pointer after returning (it waits for the GPU before it does).
        let status = unsafe {
            ff_metal_invert(
                bytes.as_mut_ptr(),
                bytes.len(),
                error.as_mut_ptr().cast(),
                error.len(),
            )
        };
        check(status, &error)
    }

    pub(super) fn adjust(bytes: &mut [u8], brightness: i32, contrast: u32) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut error = [0u8; ERROR_BYTES];
        // SAFETY: same contract as `dispatch`; `contrast` is at most 300 (checked by the caller),
        // so the cast to i32 is lossless.
        let status = unsafe {
            ff_metal_adjust(
                bytes.as_mut_ptr(),
                bytes.len(),
                brightness,
                contrast as i32,
                error.as_mut_ptr().cast(),
                error.len(),
            )
        };
        check(status, &error)
    }

    /// A reusable buffer shared with the GPU, so filling, inverting and reading it copies nothing.
    pub struct Frame {
        handle: NonNull<c_void>,
        contents: NonNull<u8>,
        len: usize,
    }

    impl Frame {
        pub fn new(len: usize) -> io::Result<Self> {
            if len == 0 {
                return Err(Error::new(ErrorKind::InvalidInput, "empty GPU frame"));
            }
            if len > MAX_BYTES {
                return Err(too_large());
            }
            let mut handle = ptr::null_mut();
            let mut contents = ptr::null_mut();
            let mut error = [0u8; ERROR_BYTES];
            // SAFETY: every pointer is valid for writes, and the error length matches.
            let status = unsafe {
                ff_metal_frame_new(
                    len,
                    &mut handle,
                    &mut contents,
                    error.as_mut_ptr().cast(),
                    error.len(),
                )
            };
            check(status, &error)?;
            match (NonNull::new(handle), NonNull::new(contents)) {
                (Some(handle), Some(contents)) => Ok(Self {
                    handle,
                    contents,
                    len,
                }),
                _ => Err(Error::other("Metal returned no buffer")),
            }
        }

        pub fn bytes_mut(&mut self) -> &mut [u8] {
            // SAFETY: `contents` is `len` initialized bytes that live as long as `handle`.
            // `&mut self` rules out other slices and a concurrent `invert`, and `invert`
            // returns only after the GPU has finished.
            unsafe { std::slice::from_raw_parts_mut(self.contents.as_ptr(), self.len) }
        }

        /// Inverts the frame in place. After an error its contents are unspecified.
        pub fn invert(&mut self) -> io::Result<()> {
            let mut error = [0u8; ERROR_BYTES];
            // SAFETY: `handle` is a live frame, `&mut self` means no slice of it is borrowed,
            // and the error pointer is valid for the length passed with it.
            let status = unsafe {
                ff_metal_frame_invert(self.handle.as_ptr(), error.as_mut_ptr().cast(), error.len())
            };
            check(status, &error)
        }
    }

    impl Drop for Frame {
        fn drop(&mut self) {
            // SAFETY: `handle` came from `ff_metal_frame_new` and is released only here.
            unsafe { ff_metal_frame_free(self.handle.as_ptr()) }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use std::io::{self, Error, ErrorKind};

    fn unsupported() -> Error {
        Error::new(
            ErrorKind::Unsupported,
            "GPU processing requires macOS Metal",
        )
    }

    pub(super) fn resize(
        _: impl io::Read,
        _: impl io::Write,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
    ) -> io::Result<()> {
        Err(unsupported())
    }

    pub(super) fn dispatch(_: &mut [u8]) -> io::Result<()> {
        Err(unsupported())
    }

    pub(super) fn adjust(_: &mut [u8], _: i32, _: u32) -> io::Result<()> {
        Err(unsupported())
    }

    /// Never constructed off macOS.
    pub enum Frame {}

    impl Frame {
        pub fn new(_: usize) -> io::Result<Self> {
            Err(unsupported())
        }

        pub fn bytes_mut(&mut self) -> &mut [u8] {
            match *self {}
        }

        pub fn invert(&mut self) -> io::Result<()> {
            match *self {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_rejects_invalid_dimensions() {
        for dims in [
            (0, 2, 2, 2),
            (3, 2, 2, 2),
            (2, 2, 8194, 2),
            (8192, 8192, 2, 2),
            (2, 2, 8192, 8192),
        ] {
            assert_eq!(
                resize(&[][..], Vec::new(), dims.0, dims.1, dims.2, dims.3)
                    .unwrap_err()
                    .kind(),
                ErrorKind::InvalidInput
            );
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn resize_is_unsupported_off_macos() {
        assert_eq!(
            resize(&[0; 6][..], Vec::new(), 2, 2, 2, 2)
                .unwrap_err()
                .kind(),
            ErrorKind::Unsupported
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn resize_rejects_empty_and_partial_first_frame() {
        for input in [&[][..], &[1, 2, 3][..]] {
            assert_eq!(
                resize(input, Vec::new(), 2, 2, 2, 2).unwrap_err().kind(),
                ErrorKind::UnexpectedEof
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a Metal GPU"]
    fn resize_ramp_multiframe_and_truncation() {
        let mut frame: Vec<u8> = (0..16).collect();
        frame.extend_from_slice(&[10, 20, 30, 40, 50, 60, 70, 80]);
        let mut input = frame.clone();
        input.extend_from_slice(&frame);
        let mut output = Vec::new();
        resize(&input[..], &mut output, 4, 4, 2, 2).unwrap();
        assert_eq!(output.len(), 12);
        for chunk in output.as_chunks::<6>().0 {
            for (&actual, expected) in chunk.iter().zip([3u8, 5, 11, 13, 25, 65]) {
                assert!(actual.abs_diff(expected) <= 1);
            }
        }
        input.push(1);
        assert_eq!(
            resize(&input[..], Vec::new(), 4, 4, 2, 2)
                .unwrap_err()
                .kind(),
            ErrorKind::UnexpectedEof
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a Metal GPU"]
    fn resize_handles_short_reads_and_clamps_edges() {
        struct Short<'a>(&'a [u8]);
        impl io::Read for Short<'_> {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                let n = out.len().min(self.0.len()).min(1);
                out[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                Ok(n)
            }
        }
        let mut output = Vec::new();
        resize(Short(&[0, 100, 200, 240, 17, 231]), &mut output, 2, 2, 4, 4).unwrap();
        assert_eq!(output.len(), 24);
        assert_eq!(
            [output[0], output[3], output[12], output[15]],
            [0, 100, 200, 240]
        );
        assert!(output[5].abs_diff(71) <= 1);
        assert_eq!(&output[16..20], &[17; 4]);
        assert_eq!(&output[20..24], &[231; 4]);
    }

    #[test]
    fn rejects_oversized_input_without_touching_it() {
        let mut bytes = vec![7; MAX_BYTES + 1];
        let error = invert(&mut bytes).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert!(bytes.iter().all(|&byte| byte == 7));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn empty_input_needs_no_device() {
        invert(&mut []).unwrap();
        adjust(&mut [], 0, 100).unwrap();
    }

    /// CPU oracle: the documented formula, truncating toward zero.
    fn scalar_adjust(bytes: &[u8], brightness: i32, contrast: u32) -> Vec<u8> {
        bytes
            .iter()
            .map(|&x| {
                let value =
                    (i64::from(x) - 128) * i64::from(contrast) / 100 + 128 + i64::from(brightness);
                value.clamp(0, 255) as u8
            })
            .collect()
    }

    #[test]
    fn oracle_truncates_toward_zero_and_clamps() {
        // (101-128)*50/100 = -13.5 -> -13, so 128-13 = 115; 0 and 255 saturate at contrast 300.
        assert_eq!(scalar_adjust(&[101, 0, 255], 0, 50), [115, 64, 191]);
        assert_eq!(scalar_adjust(&[0, 255], 0, 300), [0, 255]);
        assert_eq!(scalar_adjust(&[10, 250], 255, 100), [255, 255]);
        assert_eq!(scalar_adjust(&[10, 250], -255, 100), [0, 0]);
    }

    #[test]
    fn adjust_rejects_out_of_range_parameters_without_touching_input() {
        for (brightness, contrast) in [(256, 100), (-256, 100), (0, 301), (i32::MIN, 0)] {
            let mut bytes = [1, 2, 3];
            let error = adjust(&mut bytes, brightness, contrast).unwrap_err();
            assert_eq!(
                error.kind(),
                ErrorKind::InvalidInput,
                "{brightness} {contrast}"
            );
            assert_eq!(bytes, [1, 2, 3]);
        }
    }

    #[test]
    fn adjust_rejects_oversized_input_without_touching_it() {
        let mut bytes = vec![7; MAX_BYTES + 1];
        let error = adjust(&mut bytes, 0, 100).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert!(bytes.iter().all(|&byte| byte == 7));
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a Metal GPU"]
    fn adjust_matches_scalar_for_every_byte_and_parameter_corner() {
        let source: Vec<u8> = (0..=255).collect();
        for brightness in [-255, -128, -1, 0, 1, 77, 255] {
            for contrast in [0, 1, 33, 50, 99, 100, 101, 150, 299, 300] {
                let mut bytes = source.clone();
                adjust(&mut bytes, brightness, contrast).unwrap();
                assert_eq!(
                    bytes,
                    scalar_adjust(&source, brightness, contrast),
                    "brightness {brightness}, contrast {contrast}"
                );
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a Metal GPU"]
    fn adjust_matches_scalar_for_odd_and_large_lengths() {
        for len in [1usize, 2, 3, 31, 33, 257, 65_537, 3_000_001] {
            let source: Vec<u8> = (0..len).map(|i| (i.wrapping_mul(31) % 256) as u8).collect();
            let mut bytes = source.clone();
            adjust(&mut bytes, -40, 175).unwrap();
            assert!(bytes == scalar_adjust(&source, -40, 175), "length {len}");
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn adjust_unsupported_off_macos_and_leaves_input() {
        let mut bytes = [1, 2, 3];
        let error = adjust(&mut bytes, 10, 120).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Unsupported);
        assert_eq!(bytes, [1, 2, 3]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn frame_rejects_empty_and_oversized_lengths() {
        for len in [0, MAX_BYTES + 1] {
            let kind = Frame::new(len).err().map(|error| error.kind());
            assert_eq!(kind, Some(ErrorKind::InvalidInput), "length {len}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a Metal GPU"]
    fn reused_frame_matches_scalar_for_odd_lengths() {
        for len in [1, 2, 3, 5, 31, 33, 257, 4095, 65_537, 3_000_001] {
            let mut frame = Frame::new(len).unwrap();
            for seed in 0..4 {
                for (i, byte) in frame.bytes_mut().iter_mut().enumerate() {
                    *byte = (i.wrapping_mul(31) + seed) as u8;
                }
                let mut expected = frame.bytes_mut().to_vec();
                crate::bmp::invert_bytes(&mut expected);
                frame.invert().unwrap();
                assert!(
                    frame.bytes_mut() == expected.as_slice(),
                    "length {len}, frame {seed}"
                );
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn unsupported_off_macos_and_leaves_input() {
        let mut bytes = [1, 2, 3];
        assert_eq!(
            invert(&mut bytes).unwrap_err().kind(),
            ErrorKind::Unsupported
        );
        assert_eq!(bytes, [1, 2, 3]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a Metal GPU"]
    fn concurrent_gpu_calls_match_scalar() {
        use std::sync::{Arc, Barrier};

        const WORKERS: usize = 8;
        let barrier = Arc::new(Barrier::new(WORKERS));
        let threads: Vec<_> = (0..WORKERS)
            .map(|worker| {
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    for iteration in 0..16 {
                        let len = 4093 + worker * 257 + iteration;
                        let mut bytes: Vec<u8> = (0..len)
                            .map(|i| (i.wrapping_mul(31) + worker * 17 + iteration) as u8)
                            .collect();
                        let mut expected = bytes.clone();
                        crate::bmp::invert_bytes(&mut expected);
                        invert(&mut bytes).unwrap();
                        assert_eq!(bytes, expected, "worker {worker}, iteration {iteration}");
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a Metal GPU"]
    fn gpu_matches_scalar_for_odd_and_large_lengths() {
        for len in [
            1, 2, 3, 5, 15, 17, 31, 33, 255, 257, 4095, 65_537, 3_000_001, MAX_BYTES,
        ] {
            let source: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let mut bytes = source.clone();
            invert(&mut bytes).unwrap();
            let mismatch = bytes
                .iter()
                .zip(&source)
                .position(|(&got, &was)| got != !was);
            assert_eq!(mismatch, None, "length {len}");
        }
    }
}
