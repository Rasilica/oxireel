//! `convert` on the container shapes phones, editors and screen recorders write.
//! FFmpeg builds each input. oxireel then runs with an empty PATH.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const VIDEO: &str = "testsrc2=s=320x180:r=30:d=2";
const SAMPLE_BYTES: usize = 4;
const RATE: usize = 48_000;

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("oxireel-compat-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn ffmpeg(&self, args: &str) {
        let status = Command::new("ffmpeg")
            .current_dir(&self.0)
            .args(["-nostdin", "-v", "error"])
            .args(args.split_whitespace())
            .status()
            .unwrap();
        assert!(status.success(), "ffmpeg {args}");
    }
    fn oxireel(&self, args: &str) -> Result<String, String> {
        let out = Command::new(env!("CARGO_BIN_EXE_oxireel"))
            .current_dir(&self.0)
            .env("PATH", "")
            .args(args.split_whitespace())
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&out.stderr).into_owned();
        if out.status.success() {
            Ok(log)
        } else {
            Err(log)
        }
    }
    /// Converts `input`, returning display-ordered luma means and 48 kHz left-channel samples.
    fn convert(&self, input: &str, options: &str) -> (Vec<f64>, Vec<i16>) {
        self.oxireel(&format!("convert {input} out.mp4 {options}"))
            .unwrap_or_else(|e| panic!("{input}: {e}"));
        self.oxireel("decode out.mp4 out.yuv 0").unwrap();
        let yuv = fs::read(self.0.join("out.yuv")).unwrap();
        let means = yuv
            .chunks(320 * 180 * 3 / 2)
            .map(|f| f[..320 * 180].iter().map(|&v| f64::from(v)).sum::<f64>() / 57_600.)
            .collect();
        // Aligned output must satisfy the strict reader the other commands use.
        let pcm = match self.oxireel("decode-audio out.mp4 out.pcm") {
            Ok(_) => fs::read(self.0.join("out.pcm")).unwrap(),
            Err(_) => Vec::new(),
        };
        self.oxireel("concat joined.mp4 out.mp4 out.mp4").unwrap();
        for name in ["out.mp4", "out.yuv", "out.pcm", "joined.mp4"] {
            let _ = fs::remove_file(self.0.join(name));
        }
        let left = pcm
            .chunks(SAMPLE_BYTES)
            .map(|s| i16::from_le_bytes([s[0], s[1]]))
            .collect();
        (means, left)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(Path::new(&self.0));
    }
}

fn first_sound(pcm: &[i16]) -> usize {
    pcm.iter().position(|v| v.unsigned_abs() > 500).unwrap()
}

fn assert_near(actual: usize, expected: usize, tolerance: usize) {
    assert!(
        actual.abs_diff(expected) <= tolerance,
        "{actual} is not within {tolerance} of {expected}"
    );
}

#[test]
#[ignore = "uses FFmpeg to generate inputs"]
fn quicktime_audio_entry_is_copied_without_reencoding() {
    let dir = Dir::new("mov");
    let source = format!("-f lavfi -i {VIDEO} -f lavfi -i sine=f=440:r=48000:d=2");
    dir.ffmpeg(&format!(
        "{source} -c:v libx264 -pix_fmt yuv420p -c:a aac in.mp4"
    ));
    dir.ffmpeg("-i in.mp4 -c copy in.mov");
    let (video, sound) = dir.convert("in.mp4", "");
    let (mov_video, mov_sound) = dir.convert("in.mov", "");
    assert_eq!(video.len(), 60);
    assert_eq!((video, sound), (mov_video, mov_sound));
}

#[test]
#[ignore = "uses FFmpeg to generate inputs"]
fn delayed_audio_keeps_its_offset() {
    let dir = Dir::new("late-audio");
    dir.ffmpeg(&format!(
        "-f lavfi -i {VIDEO} -itsoffset 0.3 -f lavfi -i sine=f=440:r=48000:d=1.7 \
         -map 0 -map 1 -c:v libx264 -pix_fmt yuv420p -c:a aac in.mp4"
    ));
    let (video, sound) = dir.convert("in.mp4", "");
    assert_eq!(video.len(), 60);
    assert_eq!(sound.len(), 2 * RATE);
    assert_near(first_sound(&sound), 3 * RATE / 10, 480);
}

#[test]
#[ignore = "uses FFmpeg to generate inputs"]
fn delayed_video_holds_the_first_picture() {
    let dir = Dir::new("late-video");
    dir.ffmpeg(&format!(
        "-itsoffset 0.5 -f lavfi -i {VIDEO} -f lavfi -i sine=f=440:r=48000:d=2.5 \
         -map 0 -map 1 -c:v libx264 -pix_fmt yuv420p -c:a aac in.mp4"
    ));
    let (video, sound) = dir.convert("in.mp4", "");
    assert_eq!(video.len(), 75);
    assert_eq!(sound.len(), 5 * RATE / 2);
    assert!(first_sound(&sound) < 480);
    assert!(video[..16].iter().all(|v| (v - video[0]).abs() < 0.3));
}

#[test]
#[ignore = "uses FFmpeg to generate inputs"]
fn unequal_track_lengths_lose_neither_track() {
    let dir = Dir::new("lengths");
    for (name, seconds) in [("short", 1), ("long", 3)] {
        dir.ffmpeg(&format!(
            "-f lavfi -i {VIDEO} -f lavfi -i sine=f=440:r=48000:d={seconds} \
             -c:v libx264 -pix_fmt yuv420p -c:a aac {name}.mp4"
        ));
        let (video, sound) = dir.convert(&format!("{name}.mp4"), "");
        let expected = seconds.max(2);
        assert_near(video.len(), 30 * expected, 1);
        assert_eq!(sound.len(), video.len() * RATE / 30);
        let last = sound.iter().rposition(|v| v.unsigned_abs() > 500).unwrap();
        assert_near(last, seconds * RATE, 1500);
    }
}

#[test]
#[ignore = "uses FFmpeg to generate inputs"]
fn copied_trim_hides_frames_and_sound_before_the_edit() {
    let dir = Dir::new("trim");
    // Black for one second, then white. Silence for one second, then a tone.
    dir.ffmpeg(
        "-f lavfi -i color=black:s=320x180:r=30:d=1 -f lavfi -i color=white:s=320x180:r=30:d=1 \
         -f lavfi -i anullsrc=r=48000:cl=mono:d=1 -f lavfi -i sine=f=440:r=48000:d=1 \
         -filter_complex [0][1]concat=n=2[v];[2][3]concat=n=2:v=0:a=1[a] \
         -map [v] -map [a] -c:v libx264 -pix_fmt yuv420p -c:a aac full.mp4",
    );
    dir.ffmpeg("-ss 0.5 -i full.mp4 -c copy in.mp4");
    let (video, sound) = dir.convert("in.mp4", "");
    assert_near(video.len(), 45, 1);
    let white = video.iter().position(|&v| v > 125.).unwrap();
    assert_near(white, 15, 1);
    assert_near(first_sound(&sound), RATE / 2, RATE / 30);
}

#[test]
#[ignore = "uses FFmpeg to generate inputs"]
fn uneven_frame_times_pick_a_rate_without_dropping_pictures() {
    let dir = Dir::new("vfr");
    dir.ffmpeg(&format!(
        "-f lavfi -i {VIDEO} -c:v libx264 -pix_fmt yuv420p even.mp4"
    ));
    let (even, _) = dir.convert("even.mp4", "");
    // Whole milliseconds turn 30 fps into 33 and 34 tick steps. A pause of half a frame then puts
    // the times right between two output frames.
    for (name, frame) in [("jitter.mp4", "N"), ("half.mp4", "(N+0.5*gte(N,10))")] {
        dir.ffmpeg(&format!(
            "-f lavfi -i {VIDEO} -vf settb=1/1000,setpts='round({frame}*1000/30)' \
             -fps_mode passthrough -enc_time_base 1/1000 -video_track_timescale 1000 \
             -c:v libx264 -pix_fmt yuv420p {name}"
        ));
        for fps in ["", "fps=30"] {
            let (uneven, _) = dir.convert(name, fps);
            assert_near(uneven.len(), 60, 1);
            for (a, b) in uneven.iter().zip(&even) {
                assert!((a - b).abs() < 0.5, "{name} {fps}: {a} {b}");
            }
        }
    }
}

#[test]
#[ignore = "uses FFmpeg to generate inputs"]
fn hevc_converts_from_eight_and_ten_bits() {
    let dir = Dir::new("hevc");
    dir.ffmpeg(&format!(
        "-f lavfi -i {VIDEO} -c:v libx264 -pix_fmt yuv420p avc.mp4"
    ));
    let (avc, _) = dir.convert("avc.mp4", "");
    for format in ["yuv420p", "yuv420p10le"] {
        let name = format!("{format}.mov");
        dir.ffmpeg(&format!(
            "-f lavfi -i {VIDEO} -c:v libx265 -x265-params log-level=error -tag:v hvc1 \
             -pix_fmt {format} {name}"
        ));
        let (hevc, _) = dir.convert(&name, "");
        assert_eq!(hevc.len(), avc.len());
        for (a, b) in hevc.iter().zip(&avc) {
            assert!((a - b).abs() < 1., "{format}: {a} {b}");
        }
        dir.oxireel(&format!("thumbnail {name} {format}.png 500"))
            .unwrap();
    }
}

#[test]
#[ignore = "uses FFmpeg to generate inputs"]
fn thumbnails_of_a_copied_hevc_cut_skip_undecodable_pictures() {
    let dir = Dir::new("hevc-cut");
    dir.ffmpeg(&format!(
        "-f lavfi -i {VIDEO} -c:v libx265 -tag:v hvc1 -pix_fmt yuv420p \
         -x265-params log-level=error:keyint=15:min-keyint=15:open-gop=1:bframes=4 full.mp4"
    ));
    // The cut starts with a keyframe whose leading pictures refer to the removed part.
    dir.ffmpeg("-ss 0.8 -i full.mp4 -c copy -tag:v hvc1 cut.mp4");
    for ms in [10, 110, 410, 810] {
        dir.oxireel(&format!("thumbnail full.mp4 full-{ms}.png {}", ms + 800))
            .unwrap();
        dir.oxireel(&format!("thumbnail cut.mp4 cut-{ms}.png {ms}"))
            .unwrap();
        let read = |name| fs::read(dir.0.join(format!("{name}-{ms}.png"))).unwrap();
        assert!(read("full") == read("cut"), "{ms}");
    }
}

#[test]
#[ignore = "uses FFmpeg to generate inputs"]
fn hlg_is_mapped_to_sdr() {
    let dir = Dir::new("hlg");
    // Limited-range 10-bit luma 502 is HLG 0.5: 50.7 nits on a 1,000 nit display.
    dir.ffmpeg(
        "-f lavfi -i color=black:s=320x180:r=30:d=0.5,format=yuv420p10le,geq=lum=502:cb=512:cr=512 \
         -c:v libx265 -tag:v hvc1 -x265-params \
         log-level=error:colorprim=bt2020:transfer=arib-std-b67:colormatrix=bt2020nc hlg.mov",
    );
    let (video, _) = dir.convert("hlg.mov", "");
    assert_eq!(video.len(), 15);
    for mean in video {
        assert!((mean - 141.5).abs() < 2., "{mean}");
    }
}

#[test]
#[ignore = "uses FFmpeg to generate inputs"]
fn fragmented_input_names_the_command_to_run() {
    let dir = Dir::new("fragment");
    dir.ffmpeg(&format!(
        "-f lavfi -i {VIDEO} -f lavfi -i sine=f=440:r=48000:d=2 -c:v libx264 -pix_fmt yuv420p \
         -c:a aac -movflags frag_keyframe+empty_moov in.mp4"
    ));
    let error = dir.oxireel("convert in.mp4 out.mp4").unwrap_err();
    assert!(error.contains("oxireel flatten"), "{error}");
    dir.oxireel("flatten in.mp4 flat.mp4").unwrap();
    let (video, sound) = dir.convert("flat.mp4", "");
    assert_near(video.len(), 62, 2);
    assert_eq!(sound.len(), video.len() * RATE / 30);
}
