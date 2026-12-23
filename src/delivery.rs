//! Optional local FFmpeg backends. Only regular MP4 inputs are accepted.
use crate::{mp4, video::publish};
use std::{
    fs::File,
    io::{self, BufReader, Error, ErrorKind},
    path::Path,
    process::Command,
};
mod native;
mod send;
mod ts;
pub use native::{broadcast, broadcast_retry, transport};
pub use send::send;
fn bad() -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        "expected matching video dimensions, audio presence and valid transition duration",
    )
}
fn command() -> Command {
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-xerror",
        "-n",
    ]);
    cmd
}
fn input(cmd: &mut Command, path: &Path) -> io::Result<mp4::Info> {
    let path = path.canonicalize()?;
    if !path.is_file() {
        return Err(bad());
    }
    let info = mp4::probe(BufReader::new(File::open(&path)?))?;
    if !info.tracks.iter().any(|t| t.kind == "video") {
        return Err(bad());
    }
    cmd.args(["-protocol_whitelist", "file", "-f", "mov", "-i"])
        .arg(path);
    Ok(info)
}
fn finish(cmd: &mut Command) -> io::Result<()> {
    let status = cmd.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::other(format!("ffmpeg exited with {status}")))
    }
}
#[derive(Clone, Copy)]
pub enum Transition {
    Fade,
    WipeLeft,
    SlideRight,
}
/// Normalize both clips to 30 fps and crossfade matching audio tracks.
pub fn transition(
    first: &Path,
    second: &Path,
    out: &Path,
    ms: u64,
    effect: Transition,
) -> io::Result<()> {
    let mut cmd = command();
    let a = input(&mut cmd, first)?;
    let b = input(&mut cmd, second)?;
    let video = |i: &mp4::Info| {
        i.tracks
            .iter()
            .find(|t| t.kind == "video")
            .map(|t| (t.width, t.height))
    };
    let audio = |i: &mp4::Info| i.tracks.iter().any(|t| t.kind == "audio");
    if ms < 34
        || ms >= a.duration_ms.min(b.duration_ms)
        || video(&a) != video(&b)
        || audio(&a) != audio(&b)
    {
        return Err(bad());
    }
    let name = match effect {
        Transition::Fade => "fade",
        Transition::WipeLeft => "wipeleft",
        Transition::SlideRight => "slideright",
    };
    let seconds = |n: u64| format!("{}.{:03}", n / 1000, n % 1000);
    let d = seconds(ms);
    let offset = seconds(a.duration_ms - ms);
    let prep = "format=yuv420p,setsar=1,setpts=PTS-STARTPTS,fps=30";
    let mut graph = format!(
        "[0:v:0]{prep}[a];[1:v:0]{prep}[b];[a][b]xfade=transition={name}:duration={d}:offset={offset}[v]"
    );
    if audio(&a) {
        graph.push_str(&format!(";[0:a:0][1:a:0]acrossfade=d={d}[sound]"));
    }
    cmd.args([
        "-filter_complex",
        &graph,
        "-map",
        "[v]",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
    ]);
    if audio(&a) {
        cmd.args(["-map", "[sound]", "-c:a", "aac"]);
    }
    publish(out, |path| finish(cmd.arg(path)))
}

#[derive(Clone, Copy)]
pub enum Profile {
    VideoToolbox,
    WebM,
}
/// Hardware H.264 (software fallback disabled) or VP9 and Opus.
pub fn export(src: &Path, out: &Path, profile: Profile) -> io::Result<()> {
    let mut cmd = command();
    input(&mut cmd, src)?;
    cmd.args(["-map", "0:v:0", "-map", "0:a:0?"]);
    match profile {
        Profile::VideoToolbox => cmd.args([
            "-c:v",
            "h264_videotoolbox",
            "-allow_sw",
            "0",
            "-b:v",
            "5M",
            "-c:a",
            "aac",
            "-f",
            "mp4",
        ]),
        Profile::WebM => cmd.args([
            "-c:v",
            "libvpx-vp9",
            "-row-mt",
            "1",
            "-cpu-used",
            "4",
            "-crf",
            "32",
            "-b:v",
            "0",
            "-c:a",
            "libopus",
            "-f",
            "webm",
        ]),
    };
    publish(out, |path| finish(cmd.arg(path)))
}

/// Copy AVC/AAC into fragmented MP4 on inherited stdout, split at keyframes.
pub fn stream(src: &Path) -> io::Result<()> {
    let mut cmd = command();
    let info = input(&mut cmd, src)?;
    for (kind, codec) in [("video", "avc1"), ("audio", "mp4a")] {
        if info
            .tracks
            .iter()
            .find(|t| t.kind == kind)
            .is_some_and(|t| t.codec != codec)
        {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "expected AVC and optional AAC",
            ));
        }
    }
    finish(cmd.args([
        "-map",
        "0:v:0",
        "-map",
        "0:a:0?",
        "-c",
        "copy",
        "-movflags",
        // Wait for the first fragment so the edit list can account for B-frame delay.
        "+frag_keyframe+delay_moov+default_base_moof",
        "-f",
        "mp4",
        "pipe:1",
    ]))
}
