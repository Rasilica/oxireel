//! Explicit local FFmpeg bridge for additional demuxers and hardware encoders.
use crate::video::publish;
use std::{io, path::Path, process::Command};

#[derive(Clone, Copy)]
pub enum Encoder {
    Software,
    Crf(u8),
    Nvenc,
    QuickSync,
    Amf,
    HevcQsv,
    HevcAmf,
    HevcNvenc,
    Hevc,
}
impl Encoder {
    fn codec(self) -> &'static str {
        match self {
            Self::Software | Self::Crf(_) => "libx264",
            Self::Nvenc => "h264_nvenc",
            Self::QuickSync => "h264_qsv",
            Self::Amf => "h264_amf",
            Self::HevcQsv => "hevc_qsv",
            Self::HevcAmf => "hevc_amf",
            Self::HevcNvenc => "hevc_nvenc",
            Self::Hevc => "libx265",
        }
    }
}

fn demuxer(path: &Path) -> io::Result<&'static str> {
    let ext = path
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "mov" | "m4v" => Ok("mov"),
        "mkv" | "webm" => Ok("matroska"),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected MP4, MOV, MKV or WebM",
        )),
    }
}

pub fn transcode(input: &Path, output: &Path, encoder: Encoder) -> io::Result<()> {
    if matches!(encoder, Encoder::Crf(52..)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected CRF 0..51",
        ));
    }
    let format = demuxer(input)?;
    let file = input.canonicalize()?;
    if !file.is_file() {
        return Err(io::Error::other("expected regular input file"));
    }
    publish(output, |partial| {
        let mut cmd = Command::new("ffmpeg");
        cmd.args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-n",
            "-protocol_whitelist",
            "file",
            "-f",
            format,
            "-i",
        ])
        .arg(file)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "0:a:0?",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            encoder.codec(),
            "-c:a",
            "aac",
            "-movflags",
            "+faststart",
        ]);
        if matches!(
            encoder,
            Encoder::Hevc | Encoder::HevcAmf | Encoder::HevcQsv | Encoder::HevcNvenc
        ) {
            cmd.args(["-tag:v", "hvc1"]);
        }
        if let Encoder::Crf(q) = encoder {
            cmd.arg("-crf").arg(q.to_string());
        }
        let status = cmd.arg(partial).status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "{} failed ({status})",
                encoder.codec()
            )))
        }
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restricted_formats() {
        for ext in ["m3u8", "txt", "mpd", ""] {
            assert!(demuxer(Path::new(&format!("test.{ext}"))).is_err())
        }
        assert_eq!(demuxer(Path::new("a.MKV")).unwrap(), "matroska");
        assert_eq!(demuxer(Path::new("a.mov")).unwrap(), "mov");
        for (encoder, codec) in [
            (Encoder::Amf, "h264_amf"),
            (Encoder::HevcAmf, "hevc_amf"),
            (Encoder::HevcQsv, "hevc_qsv"),
            (Encoder::HevcNvenc, "hevc_nvenc"),
        ] {
            assert_eq!(encoder.codec(), codec);
        }
        assert_eq!(Encoder::Nvenc.codec(), "h264_nvenc");
        assert_eq!(Encoder::QuickSync.codec(), "h264_qsv");
    }
}
