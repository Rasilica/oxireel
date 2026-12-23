use oxireel::encode::{ConvertOptions, Transition, container};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    str::FromStr,
};

const DEFAULT_KBPS: u32 = 192;
const DEFAULT_QP: u8 = 28;
const MAX_SUBTITLE: u64 = 8 << 20;
const MAX_FONT: u64 = 128 << 20;

fn run(args: &[OsString]) -> io::Result<()> {
    let [command, args @ ..] = args else {
        return Err(usage());
    };
    match (command.to_str().unwrap_or_default(), args) {
        ("--version", []) => {
            println!("oxireel {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        ("probe", [input]) => probe(input),
        ("convert", [input, output, options @ ..]) => convert(input, output, options),
        ("edit", [input, output, start, end, width, height, filters @ ..]) => {
            let (gray, flip, filters) = parse_filters(filters)?;
            let options = oxireel::mp4::EditOptions {
                start_ms: decimal(start)?,
                end_ms: decimal(end)?,
                width: decimal(width)?,
                height: decimal(height)?,
                gray,
                flip,
            };
            let input = open(input)?;
            create(output, |writer| {
                oxireel::mp4::edit(input, writer, options, filters)
            })
        }
        ("concat", args) => concat(args),
        ("compress", [input, output, options @ ..]) => {
            let qp = match options {
                [] => DEFAULT_QP,
                [option] => {
                    let qp = option.to_str().and_then(|text| text.strip_prefix("qp="));
                    decimal(OsStr::new(qp.ok_or_else(usage)?))?
                }
                _ => return Err(usage()),
            };
            let input = open(input)?;
            create(output, |writer| oxireel::compress(input, writer, qp))
        }
        ("subtitle", [input, srt, font, output, size]) => {
            let text = String::from_utf8(read(srt, MAX_SUBTITLE)?).map_err(io::Error::other)?;
            let font = read(font, MAX_FONT)?;
            let layer = oxireel::subtitles::Subtitles::new(&text, font, decimal(size)?)?;
            oxireel::studio::burn(input.as_ref(), output.as_ref(), layer)
        }
        ("overlay", [input, png, output, x, y, width, opacity, start, end]) => {
            let layer = oxireel::studio::Logo::new(
                png.as_ref(),
                (decimal(x)?, decimal(y)?),
                decimal(width)?,
                decimal(opacity)?,
                decimal(start)?..decimal(end)?,
            )?;
            oxireel::studio::burn(input.as_ref(), output.as_ref(), layer)
        }
        ("transition", [first, second, output, ms, effect]) => {
            let effect = match effect.to_str() {
                Some("fade") => Transition::Fade,
                Some("wipeleft") => Transition::WipeLeft,
                Some("slideright") => Transition::SlideRight,
                _ => return Err(usage()),
            };
            oxireel::encode::transition(
                first.as_ref(),
                second.as_ref(),
                output.as_ref(),
                decimal(ms)?,
                effect,
            )
        }
        ("audio-edit", [input, output, options @ ..]) => {
            let (options, kbps) = bitrate(options)?;
            let effects = audio_options(&options)?;
            let kbps = kbps.unwrap_or(DEFAULT_KBPS);
            oxireel::audio::edit(input.as_ref(), output.as_ref(), effects, kbps)
        }
        ("thumbnail", [input, output, time, width @ ..]) if width.len() <= 1 => {
            let ms = decimal(time)?;
            let width = width.first().map(|v| decimal(v)).transpose()?;
            let format = oxireel::thumbnail::format(output.as_ref())?;
            let input = open(input)?;
            create(output, |writer| {
                oxireel::thumbnail::extract(input, writer, ms, width, format)
            })
        }
        ("remux", [input, output]) => oxireel::mp4::remux(input.as_ref(), output.as_ref()),
        ("flatten", [input, output]) => {
            let input = open(input)?;
            create(output, |writer| oxireel::mp4::flatten(input, writer))
        }
        ("hls", [input, dir]) => oxireel::mp4::package(input.as_ref(), dir.as_ref(), false),
        ("dash", [input, dir]) => oxireel::mp4::package(input.as_ref(), dir.as_ref(), true),
        #[cfg(feature = "webm")]
        ("webm", [input, output, threads @ ..]) if threads.len() <= 1 => {
            let threads = threads.first().map_or(Ok(1), |n| decimal(n))?;
            oxireel::webm::export(input.as_ref(), output.as_ref(), threads)
        }
        ("decode", [input, output, track]) => {
            let track = decimal(track)?;
            let input = open(input)?;
            create(output, |writer| container::decode(input, writer, track))
        }
        ("decode-audio", [input, output, index @ ..]) if index.len() <= 1 => {
            let index = index.first().map_or(Ok(0), |n| decimal(n))?;
            let input = open(input)?;
            create(output, |writer| {
                oxireel::audio::decode(input, writer, index)
            })
        }
        ("encode", [input, output, width, height, fps]) => {
            let (width, height, fps) = (decimal(width)?, decimal(height)?, decimal(fps)?);
            let input = open(input)?;
            create(output, |writer| {
                oxireel::encode::encode(input, writer, width, height, fps)
            })
        }
        ("extract", [input, output, track, sample]) => {
            let (track, sample) = (decimal(track)?, decimal(sample)?);
            let input = open(input)?;
            create(output, |writer| {
                container::extract(input, writer, track, sample)
            })
        }
        _ => Err(usage()),
    }
}

fn open(input: &OsStr) -> io::Result<BufReader<File>> {
    File::open(input).map(BufReader::new)
}

fn read(path: &OsStr, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("subtitle or font too large"));
    }
    Ok(bytes)
}

fn probe(path: &OsStr) -> io::Result<()> {
    let mut input = open(path)?;
    let json = if container::is_matroska(&mut input)? {
        container::probe(input)?
    } else {
        oxireel::mp4::probe(input)?.json()
    };
    writeln!(io::stdout().lock(), "{json}")
}

fn concat(args: &[OsString]) -> io::Result<()> {
    let (args, kbps) = bitrate(args)?;
    let (muted, paths): (Vec<_>, Vec<_>) = args.into_iter().partition(|arg| arg == "mute");
    let [output, inputs @ ..] = paths.as_slice() else {
        return Err(usage());
    };
    if !(2..=64).contains(&inputs.len()) || muted.len() > 1 {
        return Err(usage());
    }
    let kbps = match (muted.is_empty(), kbps) {
        (true, kbps) => Some(kbps.unwrap_or(DEFAULT_KBPS)),
        (false, None) => None,
        (false, Some(_)) => return Err(usage()),
    };
    let inputs: Vec<_> = inputs.iter().map(PathBuf::from).collect();
    oxireel::encode::concat(&inputs, output.as_ref(), kbps)
}

/// Never overwrites `output`, and removes the file it created if writing fails.
fn create(
    output: &OsStr,
    write: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>,
) -> io::Result<()> {
    let mut writer = BufWriter::new(File::create_new(output)?);
    let result = write(&mut writer).and_then(|()| writer.flush());
    if result.is_err() {
        drop(writer);
        if let Err(error) = fs::remove_file(output) {
            eprintln!("oxireel: could not remove partial output: {error}");
        }
    }
    result
}

/// ASCII digits only: integer `from_str` alone would also accept a leading `+`.
fn decimal<T: FromStr>(arg: &OsStr) -> io::Result<T> {
    arg.to_str()
        .filter(|text| text.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|text| text.parse().ok())
        .ok_or_else(usage)
}

fn parse_filters(args: &[OsString]) -> io::Result<(bool, bool, oxireel::mp4::Filters)> {
    use oxireel::mp4::{Filters, Sampling};
    let mut f = Filters::default();
    let mut seen = std::collections::HashSet::new();
    for arg in args {
        let token = arg.to_str().ok_or_else(usage)?;
        let (key, value) = token
            .split_once('=')
            .map_or((token, None), |(k, v)| (k, Some(v)));
        if !seen.insert(key) {
            return Err(usage());
        }
        match (key, value) {
            ("gray" | "hflip", None) => {}
            ("bilinear" | "bicubic", None) if f.sampling == Sampling::Nearest => {
                f.sampling = if key == "bilinear" {
                    Sampling::Bilinear
                } else {
                    Sampling::Bicubic
                };
            }
            ("crop", Some(s)) => {
                let mut values = s.split(',');
                let mut rect = [0; 4];
                for v in &mut rect {
                    *v = decimal(OsStr::new(values.next().ok_or_else(usage)?))?;
                }
                if values.next().is_some() {
                    return Err(usage());
                }
                f.crop = Some(rect);
            }
            ("rotate", Some(s)) => f.rotate = decimal(OsStr::new(s))?,
            ("brightness", Some(s)) => f.brightness = s.parse().map_err(|_| usage())?,
            ("contrast", Some(s)) => f.contrast = decimal(OsStr::new(s))?,
            ("saturation", Some(s)) => f.saturation = decimal(OsStr::new(s))?,
            ("threads", Some(s)) => f.threads = decimal(OsStr::new(s))?,
            _ => return Err(usage()),
        }
    }
    Ok((seen.contains("gray"), seen.contains("hflip"), f))
}

fn convert(input: &OsStr, output: &OsStr, args: &[OsString]) -> io::Result<()> {
    let mut options = ConvertOptions::default();
    let mut progress = false;
    let mut parallel = false;
    let mut cancel = None;
    let mut seen = std::collections::HashSet::new();
    for arg in args {
        let token = arg.to_str().ok_or_else(usage)?;
        let (key, value) = token
            .split_once('=')
            .map_or((token, None), |(k, v)| (k, Some(v)));
        if !seen.insert(key) {
            return Err(usage());
        }
        match (key, value) {
            ("fps", Some(n)) => options.fps = Some(decimal(OsStr::new(n))?),
            ("audio", Some(n)) => options.audio = Some(decimal(OsStr::new(n))?),
            ("mute", None) => options.mute = true,
            ("gray", None) => options.gray = true,
            ("hflip", None) => options.flip = true,
            ("--progress", None) => progress = true,
            ("parallel", None) => parallel = true,
            ("cabac", None) => options.cabac = true,
            ("bitrate", Some(n)) => options.bitrate = Some(decimal(OsStr::new(n))?),
            ("qp", Some(n)) => options.qp = Some(decimal(OsStr::new(n))?),
            ("preset", Some(s)) => {
                use oxireel::encode::Preset;
                options.preset = Some(match s {
                    "fast" => Preset::Fast,
                    "balanced" => Preset::Balanced,
                    "quality" => Preset::Quality,
                    _ => return Err(usage()),
                })
            }
            ("cancel-file", Some(path)) if !path.is_empty() => cancel = Some(Path::new(path)),
            _ => return Err(usage()),
        }
    }
    let report = |done, total| {
        if let Some(path) = cancel
            && path.try_exists()?
        {
            return Err(io::Error::other("conversion cancelled"));
        }
        if progress {
            eprintln!("frame={done} total={total}")
        }
        Ok(())
    };
    let mut reader = open(input)?;
    if container::is_matroska(&mut reader)? {
        if parallel {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "parallel is not supported for MKV and WebM",
            ));
        }
        return container::convert(input.as_ref(), output.as_ref(), options, report);
    }
    create(output, |writer| {
        if parallel {
            oxireel::encode::convert_parallel(reader, writer, options, report)
        } else {
            oxireel::encode::convert(reader, writer, options, report)
        }
    })
}

fn bitrate(args: &[OsString]) -> io::Result<(Vec<OsString>, Option<u32>)> {
    let mut rate = None;
    let mut rest = vec![];
    for arg in args {
        if let Some(n) = arg.to_str().and_then(|s| s.strip_prefix("bitrate=")) {
            if rate.is_some() {
                return Err(usage());
            }
            rate = Some(decimal(OsStr::new(n))?);
        } else {
            rest.push(arg.clone());
        }
    }
    Ok((rest, rate))
}

fn audio_options(args: &[OsString]) -> io::Result<oxireel::audio::Effects> {
    let mut fx = oxireel::audio::Effects::default();
    let mut seen = std::collections::HashSet::new();
    for arg in args {
        let token = arg.to_str().ok_or_else(usage)?;
        let (key, value) = if token == "mute" {
            ("volume", "0")
        } else {
            token.split_once('=').ok_or_else(usage)?
        };
        if !seen.insert(key) {
            return Err(usage());
        }
        let n = decimal(OsStr::new(value))?;
        match key {
            "volume" => fx.volume = n,
            "fade-in" => fx.fade_in_ms = n,
            "fade-out" => fx.fade_out_ms = n,
            _ => return Err(usage()),
        }
    }
    Ok(fx)
}

fn usage() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "usage: oxireel <command> ...

Run convert first. The other commands expect its constant-rate H.264/AAC MP4.
  convert IN OUT.mp4 [mute] [gray] [cabac] [qp=0..51|bitrate=KBPS] [preset=fast|balanced|quality]
          [fps=1..120] [audio=INDEX] [hflip] [parallel] [--progress] [cancel-file=PATH]
          (IN is MP4, MOV, MKV or WebM; fps, audio, hflip and parallel need MP4 or MOV)

Edit
  edit IN OUT.mp4 START_MS END_MS WIDTH HEIGHT [crop=X,Y,W,H] [rotate=DEGREES] [bilinear|bicubic]
       [threads=1..8] [brightness=N] [contrast=N] [saturation=N] [hflip] [gray]
  concat OUT.mp4 IN IN ... [mute|bitrate=64..256]
  transition FIRST SECOND OUT.mp4 MS fade|wipeleft|slideright
  subtitle IN SRT FONT OUT.mp4 SIZE
  overlay IN PNG OUT.mp4 X Y WIDTH OPACITY START_MS END_MS
  audio-edit IN OUT.mp4 [volume=0..400|mute] [fade-in=MS] [fade-out=MS] [bitrate=64..256]

Export
  compress IN OUT.mp4 [qp=0..51]   (HEVC, smaller file)
  webm IN OUT.webm [THREADS 1..8]  (AV1 and Opus)
  thumbnail IN OUT.png|jpg|webp|gif TIME_MS [WIDTH]
  hls IN NEW_DIR
  dash IN NEW_DIR

Inspect and repair
  probe IN
  remux IN OUT.mp4                 (move the index to the front)
  flatten FRAGMENTED.mp4 OUT.mp4

Development
  decode IN OUT.yuv TRACK
  decode-audio IN OUT.pcm [AUDIO_INDEX]
  encode IN.yuv OUT.mp4 WIDTH HEIGHT FPS
  extract IN OUT TRACK SAMPLE",
    )
}

fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("oxireel: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error_of(args: &[&str]) -> String {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        run(&args).unwrap_err().to_string()
    }

    #[test]
    fn rejects_wrong_arity_and_unknown_commands() {
        for args in [
            &["probe"][..],
            &["remux", "in"],
            &["remux", "in", "out", "extra"],
            &["import", "in", "out"],
            &["edit", "in", "out", "0", "1", "2"],
            &["concat", "out", "in"],
            &["concat", "out", "in", "in", "mute", "mute"],
            &["concat", "out", "in", "in", "mute", "bitrate=128"],
            &["compress", "in"],
            &["compress", "in", "out", "28"],
            &["thumbnail", "in", "out.png"],
            &["extract", "in", "out", "0"],
            &["decode", "in", "out"],
            &["decode", "in", "out", "0", "extra"],
            &["encode", "in", "out", "16", "16"],
            &["encode", "in", "out", "16", "16", "5", "extra"],
            &[],
        ] {
            assert!(error_of(args).starts_with("usage"), "{args:?}");
        }
    }

    #[test]
    fn rejects_non_decimal_edit_numbers_before_opening_input() {
        let too_big = "18446744073709551616";
        for position in 3..7 {
            for bad in ["", "+1", "-1", " 1", "1.0", "0x1", too_big] {
                let mut args = ["edit", "missing.mp4", "out.mp4", "0", "1", "2", "2"];
                args[position] = bad;
                assert!(error_of(&args).starts_with("usage"), "{args:?}");
            }
        }
        for position in [5, 6] {
            let mut args = ["edit", "missing.mp4", "out.mp4", "0", "1", "2", "2"];
            args[position] = "4294967296";
            assert!(error_of(&args).starts_with("usage"), "{args:?}");
        }
    }

    #[test]
    fn rejects_bad_extract_indices_before_opening_input() {
        for position in [3, 4] {
            for bad in ["", "+1", "-1", "1.0", "4294967296"] {
                let mut args = ["extract", "missing.mp4", "out", "0", "0"];
                args[position] = bad;
                assert!(error_of(&args).starts_with("usage"), "{args:?}");
            }
        }
    }

    #[test]
    fn rejects_bad_decode_track_before_opening_input() {
        for bad in ["", "+1", "-1", "1.0", "4294967296"] {
            let args = ["decode", "missing.mp4", "out.yuv", bad];
            assert!(error_of(&args).starts_with("usage"), "{args:?}");
        }
    }

    #[test]
    fn rejects_non_decimal_encode_numbers_before_opening_input() {
        for position in 3..6 {
            for bad in ["", "+1", "-1", " 1", "1.0", "0x1", "4294967296"] {
                let mut args = ["encode", "missing.yuv", "out.mp4", "16", "16", "5"];
                args[position] = bad;
                assert!(error_of(&args).starts_with("usage"), "{args:?}");
            }
        }
    }

    #[test]
    fn routes_valid_arguments_to_the_filesystem() {
        for args in [
            &["probe", "missing.mp4"][..],
            &["remux", "missing.mp4", "out.mp4"],
            &["convert", "missing.mp4", "out.mp4", "fps=30"],
            &["edit", "missing.mp4", "out.mp4", "0", "1", "2", "2"],
            &["concat", "out.mp4", "missing.mp4", "missing.mp4", "mute"],
            &["compress", "missing.mp4", "out.mp4", "qp=30"],
            &["extract", "missing.mp4", "out", "0", "0"],
            &["decode", "missing.mp4", "out.yuv", "0"],
            &["encode", "missing.yuv", "out.mp4", "16", "16", "5"],
        ] {
            assert!(!error_of(args).starts_with("usage"), "{args:?}");
        }
    }
}
