//! Hardware H.264 or HEVC (+ AAC) MP4 export through AVFoundation and VideoToolbox. There is no
//! software fallback: without a hardware encoder the export fails with `Unsupported`.
use std::io;
use std::path::Path;

/// Re-encodes `input` to H.264 with a VideoToolbox hardware encoder, keeping rotation and
/// any audio (as AAC). Never overwrites `output`; a failed export leaves nothing behind.
pub fn export(input: &Path, output: &Path) -> io::Result<()> {
    crate::video::publish(output, |partial| {
        platform::encode(input, partial, false, false)
    })
}

/// Re-encodes `input` to HEVC using a required VideoToolbox hardware encoder, preserving
/// rotation and any audio (as AAC). Never overwrites `output` or leaves a failed export behind.
pub fn export_hevc(input: &Path, output: &Path) -> io::Result<()> {
    crate::video::publish(output, |partial| {
        platform::encode(input, partial, true, false)
    })
}

/// Disable frame reordering to reduce hardware encoder buffering.
pub fn export_low_delay(input: &Path, output: &Path) -> io::Result<()> {
    crate::video::publish(output, |partial| {
        platform::encode(input, partial, false, true)
    })
}

/// Re-encodes `input` to hardware HEVC Main10 (10-bit P010 frames) + AAC, preserving rotation.
/// With `hdr` the source must be tagged BT.2020 primaries, PQ transfer and BT.2020 non-constant
/// luminance matrix; those tags are kept and an SDR (or HLG) source is rejected. Without `hdr`
/// the output is SDR Main10 tagged BT.709, and a PQ/HLG source is rejected. A missing Main10
/// hardware encoder fails with `Unsupported`; there is no fallback. Never overwrites `output`.
pub fn main10(input: &Path, output: &Path, hdr: bool) -> io::Result<()> {
    crate::video::publish(output, |partial| platform::main10(input, partial, hdr))
}

const MIN_FILTER_SIDE: u32 = 16;
const MAX_FILTER_SIDE: u32 = 8192;
const MAX_FILTER_PIXELS: u64 = 33_554_432;
const MAX_BRIGHTNESS: i32 = 100;
const MAX_CONTRAST: u32 = 300;

/// Resizes to `width`x`height` (even, 16..=8192 each, at most 33554432 pixels), then applies
/// `brightness` (-100..=100) and `contrast` (0..=300 percent, 100 = unchanged) on the GPU with
/// CoreImage, and encodes HEVC + AAC in hardware. Frames stream one at a time, so memory stays
/// bounded for 8K inputs. Never overwrites `output` or leaves a failed export behind.
pub fn filter(
    input: &Path,
    output: &Path,
    width: u32,
    height: u32,
    brightness: i32,
    contrast: u32,
) -> io::Result<()> {
    let side = MIN_FILTER_SIDE..=MAX_FILTER_SIDE;
    let valid = side.contains(&width)
        && side.contains(&height)
        && width.is_multiple_of(2)
        && height.is_multiple_of(2)
        && u64::from(width) * u64::from(height) <= MAX_FILTER_PIXELS
        && (-MAX_BRIGHTNESS..=MAX_BRIGHTNESS).contains(&brightness)
        && contrast <= MAX_CONTRAST;
    if !valid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "filter needs even 16..8192 sizes (max 33554432 pixels), brightness -100..100 and contrast 0..300",
        ));
    }
    crate::video::publish(output, |partial| {
        platform::filter(input, partial, width, height, brightness, contrast)
    })
}
#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::{CStr, CString, c_char, c_int};
    use std::io::{self, Error, ErrorKind};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    // Must match the status codes in hardware.m.
    const UNSUPPORTED: c_int = 1;
    const INVALID: c_int = 3;
    const ERROR_BYTES: usize = 512;

    unsafe extern "C" {
        fn ff_hardware_export(
            input: *const c_char,
            output: *const c_char,
            hevc: c_int,
            low_delay: c_int,
            error: *mut c_char,
            capacity: usize,
        ) -> c_int;
        fn ff_hardware_main10(
            input: *const c_char,
            output: *const c_char,
            hdr: c_int,
            error: *mut c_char,
            capacity: usize,
        ) -> c_int;
        fn ff_hardware_filter(
            input: *const c_char,
            output: *const c_char,
            width: c_int,
            height: c_int,
            brightness: c_int,
            contrast: c_int,
            error: *mut c_char,
            capacity: usize,
        ) -> c_int;
    }

    fn c_path(path: &Path) -> io::Result<CString> {
        CString::new(path.as_os_str().as_bytes())
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "path contains a NUL byte"))
    }

    pub(super) fn encode(
        input: &Path,
        output: &Path,
        hevc: bool,
        low_delay: bool,
    ) -> io::Result<()> {
        call(input, output, |input, output, error, capacity| {
            // SAFETY: see `call`; the extra arguments are plain integers.
            unsafe {
                ff_hardware_export(
                    input,
                    output,
                    c_int::from(hevc),
                    c_int::from(low_delay),
                    error,
                    capacity,
                )
            }
        })
    }

    pub(super) fn main10(input: &Path, output: &Path, hdr: bool) -> io::Result<()> {
        call(input, output, |input, output, error, capacity| {
            // SAFETY: see `call`; the extra argument is a plain integer.
            unsafe { ff_hardware_main10(input, output, c_int::from(hdr), error, capacity) }
        })
    }

    pub(super) fn filter(
        input: &Path,
        output: &Path,
        width: u32,
        height: u32,
        brightness: i32,
        contrast: u32,
    ) -> io::Result<()> {
        // `hardware::filter` already bounded every value, so each fits a c_int.
        let (width, height, contrast) = (width as c_int, height as c_int, contrast as c_int);
        call(input, output, |input, output, error, capacity| {
            // SAFETY: see `call`; the extra arguments are plain integers.
            unsafe {
                ff_hardware_filter(
                    input, output, width, height, brightness, contrast, error, capacity,
                )
            }
        })
    }

    /// Runs one bridge call with NUL-terminated paths and an error buffer, mapping its status.
    fn call(
        input: &Path,
        output: &Path,
        run: impl FnOnce(*const c_char, *const c_char, *mut c_char, usize) -> c_int,
    ) -> io::Result<()> {
        // Gives a precise NotFound/PermissionDenied instead of AVFoundation's vague failure.
        if !std::fs::metadata(input)?.is_file() {
            return Err(Error::new(ErrorKind::InvalidInput, "input is not a file"));
        }
        let (input, output) = (c_path(input)?, c_path(output)?);
        let mut error = [0u8; ERROR_BYTES];
        // The paths are NUL-terminated and outlive the call, and the error buffer is writable
        // for the capacity passed with it. The bridge keeps no pointer after returning.
        let status = run(
            input.as_ptr(),
            output.as_ptr(),
            error.as_mut_ptr().cast(),
            error.len(),
        );
        if status == 0 {
            return Ok(());
        }
        let kind = match status {
            UNSUPPORTED => ErrorKind::Unsupported,
            INVALID => ErrorKind::InvalidInput,
            _ => ErrorKind::Other,
        };
        let message = CStr::from_bytes_until_nul(&error)
            .map(|message| message.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "hardware export failed".into());
        Err(Error::new(kind, message))
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use std::io::{self, Error, ErrorKind};
    use std::path::Path;

    pub(super) fn encode(
        _input: &Path,
        _output: &Path,
        hevc: bool,
        _low_delay: bool,
    ) -> io::Result<()> {
        Err(Error::new(
            ErrorKind::Unsupported,
            if hevc {
                "hardware HEVC export requires macOS"
            } else {
                "hardware H.264 export requires macOS"
            },
        ))
    }

    pub(super) fn main10(_input: &Path, _output: &Path, _hdr: bool) -> io::Result<()> {
        Err(Error::new(
            ErrorKind::Unsupported,
            "hardware HEVC Main10 export requires macOS",
        ))
    }

    pub(super) fn filter(
        _input: &Path,
        _output: &Path,
        _width: u32,
        _height: u32,
        _brightness: i32,
        _contrast: u32,
    ) -> io::Result<()> {
        Err(Error::new(
            ErrorKind::Unsupported,
            "hardware CoreImage filtering requires macOS",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{export, export_hevc, filter, main10};
    use std::fs;
    use std::io::ErrorKind;
    #[cfg(target_os = "macos")]
    use std::path::Path;
    use std::path::PathBuf;

    /// Writes a small untagged 8-bit SDR H.264 clip.
    #[cfg(target_os = "macos")]
    fn sdr_clip(path: &Path) {
        let frame = vec![128; 320 * 240 * 3 / 2];
        crate::encode::encode(
            &frame.repeat(5)[..],
            fs::File::create_new(path).unwrap(),
            320,
            240,
            25,
        )
        .unwrap();
    }

    /// Returns the `hvcC` payload: byte 1 is the profile, byte 17 the luma bit depth - 8.
    #[cfg(target_os = "macos")]
    fn hvcc(bytes: &[u8]) -> &[u8] {
        let at = bytes.windows(4).position(|w| w == b"hvcC").unwrap();
        &bytes[at + 4..]
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("ff-hardware-{}-{name}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn entries(&self) -> usize {
            fs::read_dir(&self.0).unwrap().count()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn never_overwrites_an_existing_output() {
        let dir = Scratch::new("exists");
        let output = dir.0.join("out.mp4");
        fs::write(&output, b"keep").unwrap();
        let error = export(&dir.0.join("in.mp4"), &output).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&output).unwrap(), b"keep");
    }

    #[test]
    fn hevc_never_overwrites_an_existing_output() {
        let dir = Scratch::new("hevc-exists");
        let output = dir.0.join("out.mp4");
        fs::write(&output, b"keep").unwrap();
        let error = export_hevc(&dir.0.join("in.mp4"), &output).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&output).unwrap(), b"keep");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn hevc_round_trip_to_h264_when_hardware_is_available() {
        let dir = Scratch::new("hevc-roundtrip");
        let input = dir.0.join("input.mp4");
        let hevc = dir.0.join("hevc.mp4");
        let h264 = dir.0.join("h264.mp4");
        let frame = vec![128; 320 * 240 * 3 / 2];
        crate::encode::encode(
            &frame.repeat(5)[..],
            fs::File::create_new(&input).unwrap(),
            320,
            240,
            25,
        )
        .unwrap();
        match export_hevc(&input, &hevc) {
            Err(error) if error.kind() == ErrorKind::Unsupported => {
                assert!(!hevc.exists());
                return;
            }
            result => result.unwrap(),
        }
        let bytes = fs::read(&hevc).unwrap();
        assert!(bytes.windows(4).any(|w| w == b"hvc1" || w == b"hev1"));
        match export(&hevc, &h264) {
            Err(error) if error.kind() == ErrorKind::Unsupported => assert!(!h264.exists()),
            result => {
                result.unwrap();
                assert!(fs::read(&h264).unwrap().windows(4).any(|w| w == b"avc1"));
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn hevc_rejects_invalid_input_without_leaving_output() {
        let dir = Scratch::new("hevc-invalid");
        let input = dir.0.join("in.mp4");
        fs::write(&input, b"not a movie").unwrap();
        let error = export_hevc(&input, &dir.0.join("out.mp4")).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(dir.entries(), 1);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn hevc_is_unsupported_off_macos() {
        let dir = Scratch::new("hevc-unsupported");
        let error = export_hevc(&dir.0.join("in.mp4"), &dir.0.join("out.mp4")).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Unsupported);
        assert_eq!(dir.entries(), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reports_a_missing_input_and_leaves_nothing_behind() {
        let dir = Scratch::new("missing");
        let error = export(&dir.0.join("none.mp4"), &dir.0.join("out.mp4")).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
        assert_eq!(dir.entries(), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn rejects_a_file_without_video_and_leaves_no_output() {
        let dir = Scratch::new("novideo");
        let input = dir.0.join("in.mp4");
        fs::write(&input, b"not a movie").unwrap();
        let error = export(&input, &dir.0.join("out.mp4")).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(dir.entries(), 1); // only the input
    }

    #[test]
    fn filter_rejects_out_of_range_arguments_before_touching_files() {
        let dir = Scratch::new("filter-range");
        let (input, output) = (dir.0.join("in.mp4"), dir.0.join("out.mp4"));
        let cases = [
            (15, 16, 0, 100),
            (16, 8194, 0, 100),
            (8192, 8192, 0, 100), // 67M pixels exceeds the 33554432 limit
            (161, 90, 0, 100),
            (160, 91, 0, 100),
            (160, 90, i32::MIN, 100),
            (160, 90, -101, 100),
            (160, 90, 101, 100),
            (160, 90, 0, 301),
        ];
        for (width, height, brightness, contrast) in cases {
            let error = filter(&input, &output, width, height, brightness, contrast).unwrap_err();
            assert_eq!(
                error.kind(),
                ErrorKind::InvalidInput,
                "{width}x{height} {brightness} {contrast}"
            );
        }
        assert_eq!(dir.entries(), 0);
    }

    #[test]
    fn filter_accepts_the_range_limits() {
        let dir = Scratch::new("filter-limits");
        let (input, output) = (dir.0.join("in.mp4"), dir.0.join("out.mp4"));
        for (width, height, brightness, contrast) in [
            (16, 16, -100, 0),
            (4096, 8192, 100, 300),
            (7680, 4320, 0, 100),
        ] {
            let error = filter(&input, &output, width, height, brightness, contrast).unwrap_err();
            assert_ne!(error.kind(), ErrorKind::InvalidInput, "{width}x{height}");
        }
    }

    #[test]
    fn filter_never_overwrites_an_existing_output() {
        let dir = Scratch::new("filter-exists");
        let output = dir.0.join("out.mp4");
        fs::write(&output, b"keep").unwrap();
        let error = filter(&dir.0.join("in.mp4"), &output, 160, 90, 0, 100).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&output).unwrap(), b"keep");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn filter_is_unsupported_off_macos() {
        let dir = Scratch::new("filter-unsupported");
        let error = filter(
            &dir.0.join("in.mp4"),
            &dir.0.join("out.mp4"),
            160,
            90,
            10,
            120,
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Unsupported);
        assert_eq!(dir.entries(), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn filter_resizes_to_hevc_when_hardware_is_available() {
        let dir = Scratch::new("filter-roundtrip");
        let (input, output) = (dir.0.join("input.mp4"), dir.0.join("out.mp4"));
        let frame = vec![128; 320 * 240 * 3 / 2];
        crate::encode::encode(
            &frame.repeat(5)[..],
            fs::File::create_new(&input).unwrap(),
            320,
            240,
            25,
        )
        .unwrap();
        match filter(&input, &output, 160, 120, 20, 150) {
            Err(error) if error.kind() == ErrorKind::Unsupported => assert!(!output.exists()),
            result => {
                result.unwrap();
                let bytes = fs::read(&output).unwrap();
                assert!(bytes.windows(4).any(|w| w == b"hvc1" || w == b"hev1"));
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn filter_rejects_a_file_without_video_and_leaves_no_output() {
        let dir = Scratch::new("filter-novideo");
        let input = dir.0.join("in.mp4");
        fs::write(&input, b"not a movie").unwrap();
        let error = filter(&input, &dir.0.join("out.mp4"), 160, 90, 0, 100).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(dir.entries(), 1);
    }

    #[test]
    fn main10_never_overwrites_an_existing_output() {
        for hdr in [false, true] {
            let dir = Scratch::new(&format!("main10-exists-{hdr}"));
            let output = dir.0.join("out.mp4");
            fs::write(&output, b"keep").unwrap();
            let error = main10(&dir.0.join("in.mp4"), &output, hdr).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::AlreadyExists);
            assert_eq!(fs::read(&output).unwrap(), b"keep");
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn main10_is_unsupported_off_macos() {
        for hdr in [false, true] {
            let dir = Scratch::new(&format!("main10-unsupported-{hdr}"));
            let error = main10(&dir.0.join("in.mp4"), &dir.0.join("out.mp4"), hdr).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::Unsupported);
            assert_eq!(dir.entries(), 0);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn main10_reports_a_missing_input_and_leaves_nothing_behind() {
        let dir = Scratch::new("main10-missing");
        let error = main10(&dir.0.join("none.mp4"), &dir.0.join("out.mp4"), false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
        assert_eq!(dir.entries(), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn main10_rejects_a_file_without_video_and_leaves_no_output() {
        let dir = Scratch::new("main10-novideo");
        let input = dir.0.join("in.mp4");
        fs::write(&input, b"not a movie").unwrap();
        for hdr in [false, true] {
            let error = main10(&input, &dir.0.join("out.mp4"), hdr).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
            assert_eq!(dir.entries(), 1);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn main10_hdr_rejects_an_sdr_source_without_leaving_output() {
        let dir = Scratch::new("main10-hdr-sdr");
        let input = dir.0.join("input.mp4");
        sdr_clip(&input);
        let error = main10(&input, &dir.0.join("out.mp4"), true).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert!(error.to_string().contains("PQ"), "{error}");
        assert_eq!(dir.entries(), 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn main10_sdr_writes_a_main10_hevc_when_hardware_is_available() {
        let dir = Scratch::new("main10-sdr");
        let (input, output) = (dir.0.join("input.mp4"), dir.0.join("out.mp4"));
        sdr_clip(&input);
        match main10(&input, &output, false) {
            Err(error) if error.kind() == ErrorKind::Unsupported => assert!(!output.exists()),
            result => {
                result.unwrap();
                let bytes = fs::read(&output).unwrap();
                assert!(bytes.windows(4).any(|w| w == b"hvc1" || w == b"hev1"));
                let config = hvcc(&bytes);
                assert_eq!(config[1] & 0x1f, 2, "general_profile_idc is Main10");
                assert_eq!(config[17] & 0x07, 2, "luma bit depth is 10");
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn is_unsupported_off_macos() {
        let dir = Scratch::new("unsupported");
        let error = export(&dir.0.join("in.mp4"), &dir.0.join("out.mp4")).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Unsupported);
        assert_eq!(dir.entries(), 0);
    }
}
