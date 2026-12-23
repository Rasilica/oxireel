use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    process::Command,
};

const WIDTH: usize = 1280;
const HEIGHT: usize = 720;
const FRAMES: usize = 26;

#[test]
#[ignore = "requires FFmpeg with libx264 and AAC"]
fn dense_parallel_matches_dense_for_unaligned_idrs_bframes_and_aac() {
    let dir = std::env::temp_dir().join(format!("ff-ranges-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let ffmpeg = |args: &[&str]| run_ffmpeg(&dir, args);
    moving_box(&dir, "in.mp4", 80);
    let audio = |name: &str| ffmpeg(&["-i", name, "-map", "0:a", "-c", "copy", "-f", "adts", "-"]);
    let source = audio("in.mp4");
    assert!(!source.is_empty());
    let path = dir.join("out.mp4");
    let mut dense = Vec::new();
    for mode in ["dense", "dense-parallel", "archive", "lean"] {
        let bytes = run_ff(&dir, "in.mp4", "out.mp4", mode);
        if mode == "dense" {
            dense = bytes.clone();
        } else if mode == "dense-parallel" {
            assert!(bytes == dense, "dense-parallel changed the MP4");
        }
        // Keys at samples 1, 9, 17 and 25: 8-frame GOPs over 26 frames.
        let stss = bytes.windows(4).rposition(|w| w == b"stss").unwrap();
        assert_eq!(
            &bytes[stss + 8..stss + 28],
            &[0, 0, 0, 4, 0, 0, 0, 1, 0, 0, 0, 9, 0, 0, 0, 17, 0, 0, 0, 25],
            "{mode}: stss"
        );
        let video = ffmpeg(&[
            "-i",
            "out.mp4",
            "-an",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "rawvideo",
            "-",
        ]);
        assert_eq!(
            video.len(),
            FRAMES * WIDTH * HEIGHT * 3 / 2,
            "{mode}: frames"
        );
        assert!(audio("out.mp4") == source, "{mode}: audio payload");
        fs::remove_file(&path).unwrap();
    }
    fs::remove_dir_all(dir).unwrap();
}

const PADDED_FRAMES: usize = 49;
// A 32-bit size keeps the trailing `free` atom a plain 8-byte header; this
// is just over 1 GiB, so a reader that buffers the atom would need >1 GiB.
const FREE_ATOM_SIZE: u64 = (1 << 30) + 4096;

fn run_tool(dir: &Path, name: &str, args: &[&str]) -> Vec<u8> {
    let result = Command::new(name)
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

fn moving_box(dir: &Path, name: &str, speed: u32) {
    // A small moving box over a solid color keeps debug encodes fast. The
    // source IDRs (every 6 frames) do not line up with the 8-frame output GOPs.
    run_ffmpeg(
        dir,
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=0x204060:s=1280x720:r=2:d=13",
            "-f",
            "lavfi",
            "-i",
            "color=c=white:s=64x64:r=2:d=13",
            "-f",
            "lavfi",
            "-i",
            "sine=r=48000:d=13",
            "-filter_complex",
            &format!("[0:v][1:v]overlay=x=t*{speed}:y=300,format=yuv420p[v]"),
            "-map",
            "[v]",
            "-map",
            "2:a",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "6",
            "-keyint_min",
            "6",
            "-sc_threshold",
            "0",
            "-bf",
            "2",
            "-c:a",
            "aac",
            name,
        ],
    );
}

fn run_ffmpeg(dir: &Path, args: &[&str]) -> Vec<u8> {
    let mut all = vec!["-nostdin", "-v", "error", "-xerror"];
    all.extend_from_slice(args);
    run_tool(dir, "ffmpeg", &all)
}

fn run_ff(dir: &Path, input: &str, output: &str, mode: &str) -> Vec<u8> {
    let result = Command::new(env!("CARGO_BIN_EXE_ff"))
        .env("PATH", "")
        .current_dir(dir)
        .args(["hevc-mp4", input, output, "28", mode])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{mode} {input}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    fs::read(dir.join(output)).unwrap()
}

#[test]
#[ignore = "requires FFmpeg with libx264 and AAC"]
fn dense_parallel_ignores_a_sparse_trailing_free_atom_over_one_gib() {
    let dir = std::env::temp_dir().join(format!("ff-ranges-padded-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    // 49 frames at 1 fps with closed IDRs every 4 frames, B-frames and AAC.
    run_ffmpeg(
        &dir,
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=0x204060:s=1280x720:r=1:d=49",
            "-f",
            "lavfi",
            "-i",
            "color=c=white:s=64x64:r=1:d=49",
            "-f",
            "lavfi",
            "-i",
            "sine=r=48000:d=49",
            "-filter_complex",
            "[0:v][1:v]overlay=x=t*20:y=300,format=yuv420p[v]",
            "-map",
            "[v]",
            "-map",
            "2:a",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "4",
            "-keyint_min",
            "4",
            "-sc_threshold",
            "0",
            "-bf",
            "2",
            "-x264-params",
            "open-gop=0",
            "-c:a",
            "aac",
            "in.mp4",
        ],
    );
    let audio = |name: &str| {
        run_ffmpeg(
            &dir,
            &["-i", name, "-map", "0:a", "-c", "copy", "-f", "adts", "-"],
        )
    };
    let source_audio = audio("in.mp4");
    assert!(!source_audio.is_empty());

    // Append a valid `free` atom whose payload is a sparse hole, never written.
    let padded = dir.join("padded.mp4");
    fs::copy(dir.join("in.mp4"), &padded).unwrap();
    let original_len = fs::metadata(&padded).unwrap().len();
    let mut file = OpenOptions::new().append(true).open(&padded).unwrap();
    file.write_all(&(FREE_ATOM_SIZE as u32).to_be_bytes())
        .unwrap();
    file.write_all(b"free").unwrap();
    file.set_len(original_len + FREE_ATOM_SIZE).unwrap();
    drop(file);
    assert_eq!(
        fs::metadata(&padded).unwrap().len(),
        original_len + FREE_ATOM_SIZE
    );

    let reference = run_ff(&dir, "in.mp4", "dense.mp4", "dense");
    let output = run_ff(&dir, "padded.mp4", "padded-out.mp4", "dense-parallel");
    assert!(
        output == reference,
        "padding changed the dense-parallel MP4"
    );

    let stss = output.windows(4).rposition(|w| w == b"stss").unwrap();
    let keys = u32::from_be_bytes(output[stss + 8..stss + 12].try_into().unwrap());
    assert_eq!(keys as usize, PADDED_FRAMES.div_ceil(4));
    let video = run_ffmpeg(
        &dir,
        &[
            "-i",
            "padded-out.mp4",
            "-an",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "rawvideo",
            "-",
        ],
    );
    assert_eq!(
        video.len(),
        PADDED_FRAMES * WIDTH * HEIGHT * 3 / 2,
        "frames"
    );
    assert!(audio("padded-out.mp4") == source_audio, "audio payload");
    fs::remove_dir_all(dir).unwrap();
}

const IDR_GROUP: usize = 12;
const OUTPUT_GOP: usize = 4;
const CADENCE_FRAMES: usize = 9 * IDR_GROUP + 3;

#[test]
#[ignore = "requires FFmpeg with libx264 and AAC"]
fn dense_parallel_matches_dense_for_nine_idr_groups_and_a_short_tail() {
    let dir = std::env::temp_dir().join(format!("ff-ranges-cadence-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    // 111 frames at 1 fps: closed 12-frame IDR groups with B-frames, plus AAC.
    let input = [
        "color=c=0x204060:s=1280x720:r=1:d=111",
        "color=c=white:s=64x64:r=1:d=111",
        "sine=r=48000:d=111",
    ];
    let mut args = Vec::new();
    for source in input {
        args.extend(["-f", "lavfi", "-i", source]);
    }
    args.extend([
        "-filter_complex",
        "[0:v][1:v]overlay=x=t*5:y=300,format=yuv420p[v]",
        "-map",
        "[v]",
        "-map",
        "2:a",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-g",
        "12",
        "-keyint_min",
        "12",
        "-sc_threshold",
        "0",
        "-bf",
        "2",
        "-x264-params",
        "open-gop=0",
        "-c:a",
        "aac",
        "in.mp4",
    ]);
    run_ffmpeg(&dir, &args);
    let audio = |name: &str| {
        run_ffmpeg(
            &dir,
            &["-i", name, "-map", "0:a", "-c", "copy", "-f", "adts", "-"],
        )
    };
    let source_audio = audio("in.mp4");
    assert!(!source_audio.is_empty());

    let dense = run_ff(&dir, "in.mp4", "dense.mp4", "dense");
    let parallel = run_ff(&dir, "in.mp4", "parallel.mp4", "dense-parallel");
    assert!(dense == parallel, "dense-parallel changed the MP4");

    let stss = parallel.windows(4).rposition(|w| w == b"stss").unwrap();
    let keys = u32::from_be_bytes(parallel[stss + 8..stss + 12].try_into().unwrap());
    assert_eq!(keys as usize, CADENCE_FRAMES.div_ceil(OUTPUT_GOP));
    assert_eq!(keys, 28);
    // Decode to a null sink; the progress report carries the frame count.
    let progress = run_ffmpeg(
        &dir,
        &[
            "-i",
            "parallel.mp4",
            "-an",
            "-fps_mode",
            "passthrough",
            "-progress",
            "pipe:1",
            "-f",
            "null",
            "-",
        ],
    );
    let decoded = String::from_utf8_lossy(&progress)
        .lines()
        .filter_map(|line| line.strip_prefix("frame=")?.trim().parse::<usize>().ok())
        .next_back()
        .expect("progress reported no frame count");
    assert_eq!(decoded, CADENCE_FRAMES, "frames");
    assert!(audio("parallel.mp4") == source_audio, "audio payload");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "requires FFmpeg with libx264 and AAC"]
fn lean_is_deterministic_across_gops_for_different_motion() {
    let dir = std::env::temp_dir().join(format!("ff-ranges-lean-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    // 26 frames at 2 fps span four 4 s GOPs; only the box speed differs.
    let mut outputs = Vec::new();
    for (name, speed) in [("slow.mp4", 20), ("fast.mp4", 80)] {
        moving_box(&dir, name, speed);
        let first = run_ff(&dir, name, &format!("first-{name}"), "lean");
        let second = run_ff(&dir, name, &format!("second-{name}"), "lean");
        assert!(first == second, "{name}: repeated lean MP4 differs");
        let stss = first.windows(4).rposition(|w| w == b"stss").unwrap();
        assert_eq!(
            &first[stss + 8..stss + 28],
            &[0, 0, 0, 4, 0, 0, 0, 1, 0, 0, 0, 9, 0, 0, 0, 17, 0, 0, 0, 25],
            "{name}: stss"
        );
        outputs.push(first);
    }
    assert!(outputs[0] != outputs[1], "motion did not change the MP4");
    fs::remove_dir_all(dir).unwrap();
}

const PHASE_W: usize = 160;
const PHASE_H: usize = 96;
const PHASE_GOP: usize = 8;
// Four 8-frame GOPs plus one frame: the last key (sample 33) has no pair.
const PHASE_FRAMES: usize = 4 * PHASE_GOP + 1;
const MARKER_SIZE: usize = 64;
const MARKER_STEP: usize = 6;
const MARKER_TOLERANCE: usize = 3;

/// Luma marker `16 + 6 * index` in the top-left block; content phases per GOP:
/// still, small moving box, coherent horizontal pan, noise (last frame: still).
fn phase_frame(index: usize) -> Vec<u8> {
    let (phase, step) = (index / PHASE_GOP, index % PHASE_GOP);
    let mut seed = (index as u32 + 1).wrapping_mul(2_654_435_761);
    let mut frame = vec![0u8; PHASE_W * PHASE_H * 3 / 2];
    for y in 0..PHASE_H {
        for x in 0..PHASE_W {
            let still = 40 + ((x + y) / 2) as u8;
            frame[y * PHASE_W + x] = if y < MARKER_SIZE && x < MARKER_SIZE {
                (16 + MARKER_STEP * index) as u8
            } else {
                match phase {
                    1 if (68 + 8 * step..94 + 8 * step).contains(&x) && (24..88).contains(&y) => {
                        220
                    }
                    2 => 60 + (((x + 4 * step) * 37 + y * 13) % 128) as u8,
                    3 => {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        16 + ((seed >> 24) as u8) % 224
                    }
                    _ => still,
                }
            };
        }
    }
    frame[PHASE_W * PHASE_H..].fill(128);
    frame
}

#[test]
#[ignore = "requires FFmpeg with libx264"]
fn lean_keeps_every_frame_in_order_across_content_changes_and_an_unpaired_last_key() {
    let dir = std::env::temp_dir().join(format!("ff-ranges-phases-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let raw: Vec<u8> = (0..PHASE_FRAMES).flat_map(phase_frame).collect();
    fs::write(dir.join("in.yuv"), raw).unwrap();
    for (width, height) in [(PHASE_W, PHASE_H), (1280, 736)] {
        check_lean_phases(&dir, width, height);
    }
    fs::remove_dir_all(dir).unwrap();
}

fn check_lean_phases(dir: &Path, width: usize, height: usize) {
    let input = format!("in-{width}.mp4");
    let output = format!("out-{width}.mp4");
    run_ffmpeg(
        dir,
        &[
            "-f",
            "rawvideo",
            "-pix_fmt",
            "yuv420p",
            "-s",
            "160x96",
            "-r",
            "2",
            "-i",
            "in.yuv",
            "-vf",
            &format!("scale={width}:{height}:flags=neighbor"),
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-crf",
            "18",
            "-g",
            "6",
            "-keyint_min",
            "6",
            "-sc_threshold",
            "0",
            "-bf",
            "2",
            &input,
        ],
    );
    let bytes = run_ff(dir, &input, &output, "lean");
    check_lean_samples(dir, &output, &bytes, width, height);
}

fn check_lean_samples(dir: &Path, output: &str, bytes: &[u8], width: usize, height: usize) {
    let stss = bytes.windows(4).rposition(|w| w == b"stss").unwrap();
    assert_eq!(
        &bytes[stss + 8..stss + 32],
        &[
            0, 0, 0, 5, 0, 0, 0, 1, 0, 0, 0, 9, 0, 0, 0, 17, 0, 0, 0, 25, 0, 0, 0, 33
        ],
        "stss"
    );
    assert_eq!(
        bytes.windows(4).filter(|w| *w == b"hvcC").count(),
        1,
        "hvcC"
    );

    let decoded = run_ffmpeg(
        dir,
        &[
            "-i",
            output,
            "-an",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "rawvideo",
            "-",
        ],
    );
    let frame_len = width * height * 3 / 2;
    assert_eq!(decoded.len(), PHASE_FRAMES * frame_len, "frames");
    for (index, frame) in decoded.chunks(frame_len).enumerate() {
        // Mean of a block well inside the marker, away from coded-block edges.
        let (lo, hi) = (16, MARKER_SIZE - 16);
        let sum: usize = (lo..hi)
            .flat_map(|y| (lo..hi).map(move |x| frame[y * width + x] as usize))
            .sum();
        let mean = sum / ((hi - lo) * (hi - lo));
        let expected = 16 + MARKER_STEP * index;
        assert!(
            mean.abs_diff(expected) <= MARKER_TOLERANCE,
            "{width}x{height} frame {index}: marker {mean}, expected {expected}"
        );
    }
}
