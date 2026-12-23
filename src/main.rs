mod compat;
use ff::{
    bmp::Image,
    video::{self, Operation},
};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Seek, Write},
    path::Path,
    process::ExitCode,
    str::FromStr,
};

fn run(args: &[OsString]) -> io::Result<()> {
    match args {
        #[cfg(feature = "webm")]
        [cmd, input, out, n] if cmd == "webm" => {
            ff::webm::export_threads(input.as_ref(), out.as_ref(), decimal(n)?)
        }
        [cmd, input, out, q, preset] if cmd == "crf" || cmd == "hevc-mp4" => {
            let mode = match (cmd.to_str(), preset.to_str()) {
                (Some("crf"), Some("fast")) => ff::quality::Mode::Fast(decimal(q)?),
                (Some("crf"), Some("compact")) => ff::quality::Mode::Compact(decimal(q)?),
                (Some("crf"), Some("motion")) => ff::quality::Mode::Motion(decimal(q)?),
                (Some("hevc-mp4"), Some("motion")) => ff::quality::Mode::HevcMotion(decimal(q)?),
                (Some("hevc-mp4"), Some("adaptive")) => {
                    ff::quality::Mode::HevcAdaptive(decimal(q)?)
                }
                (Some("hevc-mp4"), Some("efficient")) => {
                    ff::quality::Mode::HevcEfficient(decimal(q)?)
                }
                (Some("hevc-mp4"), Some("dense")) => ff::quality::Mode::HevcDense(decimal(q)?),
                (Some("hevc-mp4"), Some("dense-parallel")) => {
                    ff::quality::Mode::HevcDenseParallel(decimal(q)?)
                }
                (Some("hevc-mp4"), Some("archive")) => ff::quality::Mode::HevcArchive(decimal(q)?),
                (Some("hevc-mp4"), Some("lean")) => ff::quality::Mode::HevcLean(decimal(q)?),
                (Some("hevc-mp4"), Some("balanced")) => {
                    ff::quality::Mode::HevcBalanced(decimal(q)?)
                }
                (Some("hevc-mp4"), Some("quality")) => ff::quality::Mode::Quality(decimal(q)?),
                _ => return Err(usage()),
            };
            let reader = BufReader::new(File::open(input)?);
            create(out, |writer| ff::quality::export(reader, writer, mode))
        }
        [cmd, input, out, q, preset, threads]
            if (cmd == "crf" || cmd == "hevc-mp4") && preset == "motion" =>
        {
            let reader = BufReader::new(File::open(input)?);
            create(out, |writer| {
                if cmd == "crf" {
                    ff::quality::export_motion(reader, writer, decimal(q)?, decimal(threads)?)
                } else {
                    ff::quality::export_hevc_motion(reader, writer, decimal(q)?, decimal(threads)?)
                }
            })
        }
        [cmd, input, out, mode] if cmd == "main10" => ff::hardware::main10(
            input.as_ref(),
            out.as_ref(),
            match mode.to_str() {
                Some("pq") => true,
                Some("sdr") => false,
                _ => return Err(usage()),
            },
        ),
        [cmd, input, out, q] if cmd == "hevc-mp4" || cmd == "crf" => {
            let mode = if cmd == "crf" {
                ff::quality::Mode::Crf(decimal(q)?)
            } else if let Some(kbps) = q.to_str().and_then(|s| s.strip_prefix("bitrate=")) {
                ff::quality::Mode::HevcBitrate(bitrate_kbps(kbps)?)
            } else {
                ff::quality::Mode::Hevc(decimal(q)?)
            };
            let reader = BufReader::new(File::open(input)?);
            create(out, |writer| ff::quality::export(reader, writer, mode))
        }
        [cmd, input, out, w, h, b, c] if cmd == "filter-gpu" => ff::hardware::filter(
            input.as_ref(),
            out.as_ref(),
            decimal(w)?,
            decimal(h)?,
            b.to_str().and_then(|s| s.parse().ok()).ok_or_else(usage)?,
            decimal(c)?,
        ),
        [cmd, input, out, q] if cmd == "encode-hevc-rust" => {
            let reader = BufReader::new(File::open(input)?);
            create(out, |writer| {
                ff::hevc_encode::encode(reader, writer, decimal(q)?)
            })
        }
        [cmd, input, out, q] if cmd == "crf-ffmpeg" => ff::import::transcode(
            input.as_ref(),
            out.as_ref(),
            ff::import::Encoder::Crf(decimal(q)?),
        ),
        [cmd, input, out, b, c] if cmd == "adjust-gpu" => {
            let brightness = b
                .to_str()
                .and_then(|s| s.parse::<i32>().ok())
                .ok_or_else(usage)?;
            let contrast = decimal(c)?;
            let reader = BufReader::new(File::open(input)?);
            create(out, |writer| {
                ff::encode::render(
                    reader,
                    writer,
                    Default::default(),
                    |_, _| Ok(()),
                    |_, w, h, data| {
                        ff::adjust_luma(&mut data[..w as usize * h as usize], brightness, contrast)
                    },
                )
            })
        }
        [cmd, input, out, bits, tail @ ..]
            if cmd == "decode-hevc-rust" && (bits == "8" || bits == "10") && tail.len() <= 1 =>
        {
            let track = tail.first().map(|n| decimal(n)).transpose()?.unwrap_or(0);
            let reader = BufReader::new(File::open(input)?);
            create(out, |writer| {
                ff::mp4::software_hevc(reader, track, bits == "10", |_, _, data| {
                    writer.write_all(data)
                })
            })
        }
        [cmd, input, out, tail @ ..] if cmd == "tonemap-pq" && tail.len() <= 1 => {
            let track = tail.first().map(|n| decimal(n)).transpose()?.unwrap_or(0);
            let reader = BufReader::new(File::open(input)?);
            create(out, |writer| ff::tonemap::pq(reader, track, writer))
        }
        [cmd, input, out, n, mode] if cmd == "gop" && mode == "compact" => {
            let reader = BufReader::new(File::open(input)?);
            create(out, |writer| {
                ff::encode::compact(reader, writer, decimal(n)?)
            })
        }
        [cmd, input, out] if cmd == "ts" => create(out, |writer| {
            ff::delivery::transport(input.as_ref(), writer)
        }),
        [cmd, input, out, sw, sh, dw, dh] if cmd == "resize-gpu" => create(out, |writer| {
            ff::resize_gpu(
                BufReader::new(File::open(input)?),
                writer,
                decimal(sw)?,
                decimal(sh)?,
                decimal(dw)?,
                decimal(dh)?,
            )
        }),
        [cmd, input, url, n] if cmd == "send" => ff::delivery::broadcast_retry(
            input.as_ref(),
            url.to_str().ok_or_else(usage)?,
            decimal(n)?,
        ),
        [cmd, input, url] if cmd == "send" => {
            ff::delivery::broadcast(input.as_ref(), url.to_str().ok_or_else(usage)?)
        }
        [cmd, input, url] if cmd == "send-ffmpeg" => {
            ff::delivery::send(input.as_ref(), url.to_str().ok_or_else(usage)?)
        }
        [cmd, input, out, n] if cmd == "gop" => {
            let jobs = decimal(n)?;
            let reader = BufReader::new(File::open(input)?);
            create(out, |writer| ff::encode::gop(reader, writer, jobs))
        }
        [cmd, input, out, bits] if cmd == "decode-hevc" && (bits == "8" || bits == "10") => {
            create(out, |writer| {
                ff::hevc::decode(input.as_ref(), writer, bits == "10")
            })
        }
        [cmd, input, out] if cmd == "hls" || cmd == "dash" => {
            ff::mp4::package(input.as_ref(), out.as_ref(), cmd == "dash")
        }
        [cmd, jobs, dir, inputs @ ..] if cmd == "batch" => ff::batch::batch(
            decimal(jobs)?,
            dir.as_ref(),
            &inputs
                .iter()
                .map(std::path::PathBuf::from)
                .collect::<Vec<_>>(),
        ),
        [cmd, input, out, tail @ ..]
            if cmd == "import" && (tail.is_empty() || matches!(tail,[m] if m=="mute")) =>
        {
            ff::encode::container::import(input.as_ref(), out.as_ref(), !tail.is_empty())
        }
        [cmd] if cmd == "--version" => {
            println!("ff {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        [cmd, input, c, copy, out] if cmd == "-i" && c == "-c" && copy == "copy" => {
            video::process(input.as_ref(), out.as_ref(), Operation::Remux)
        }
        [cmd, input, tail @ ..] if cmd == "-i" => compat::run(input, tail),
        [cmd, out, inputs @ ..] if cmd == "mix" && (1..=2).contains(&inputs.len()) => {
            let paths = inputs
                .iter()
                .map(std::path::PathBuf::from)
                .collect::<Vec<_>>();
            create(out, |writer| ff::music::mix(&paths, writer))
        }
        [cmd, input] if cmd == "y4m" => ff::decode::y4m(
            BufReader::new(File::open(input)?),
            BufWriter::new(io::stdout().lock()),
        ),
        [cmd, input, srt, font, out, size] if cmd == "subtitle" => {
            let read = |path: &OsStr, limit: u64| -> io::Result<Vec<u8>> {
                let mut bytes = Vec::new();
                File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
                if bytes.len() as u64 > limit {
                    return Err(io::Error::other("subtitle or font too large"));
                }
                Ok(bytes)
            };
            let text = String::from_utf8(read(srt, 8 << 20)?).map_err(io::Error::other)?;
            let layer =
                ff::subtitles::Subtitles::new(&text, read(font, 128 << 20)?, decimal(size)?)?;
            ff::studio::burn(input.as_ref(), out.as_ref(), layer)
        }
        [cmd, a, b, out, d, kind] if cmd == "transition" || cmd == "transition-ffmpeg" => {
            use ff::delivery::Transition::*;
            let effect = match kind.to_str() {
                Some("fade") => Fade,
                Some("wipeleft") => WipeLeft,
                Some("slideright") => SlideRight,
                _ => return Err(usage()),
            };
            let transition = if cmd == "transition" {
                ff::encode::transition
            } else {
                ff::delivery::transition
            };
            transition(a.as_ref(), b.as_ref(), out.as_ref(), decimal(d)?, effect)
        }
        [cmd, input, out] if cmd == "hevc" => {
            ff::hardware::export_hevc(input.as_ref(), out.as_ref())
        }
        [cmd, input, out] if cmd == "hls-ffmpeg" || cmd == "dash-ffmpeg" => {
            ff::package::package(input.as_ref(), out.as_ref(), cmd == "dash-ffmpeg")
        }
        [cmd, input, out]
            if matches!(
                cmd.to_str(),
                Some(
                    "amf-ffmpeg"
                        | "hevc-amf-ffmpeg"
                        | "hevc-qsv-ffmpeg"
                        | "hevc-nvenc-ffmpeg"
                        | "import-ffmpeg"
                        | "nvenc-ffmpeg"
                        | "qsv-ffmpeg"
                        | "hevc-ffmpeg"
                )
            ) =>
        {
            use ff::import::Encoder::*;
            let encoder = match cmd.to_str() {
                Some("amf-ffmpeg") => Amf,
                Some("hevc-amf-ffmpeg") => HevcAmf,
                Some("hevc-qsv-ffmpeg") => HevcQsv,
                Some("hevc-nvenc-ffmpeg") => HevcNvenc,
                Some("nvenc-ffmpeg") => Nvenc,
                Some("qsv-ffmpeg") => QuickSync,
                Some("hevc-ffmpeg") => Hevc,
                _ => Software,
            };
            ff::import::transcode(input.as_ref(), out.as_ref(), encoder)
        }
        [cmd, input, out, mode] if cmd == "hardware" && mode == "low-delay" => {
            ff::hardware::export_low_delay(input.as_ref(), out.as_ref())
        }
        [cmd, input, out] if cmd == "hardware" => {
            ff::hardware::export(input.as_ref(), out.as_ref())
        }
        #[cfg(feature = "webm")]
        [cmd, input, out] if cmd == "webm" => ff::webm::export(input.as_ref(), out.as_ref()),
        [cmd, input, out] if cmd == "hardware-ffmpeg" || cmd == "webm-ffmpeg" => {
            use ff::delivery::Profile::*;
            ff::delivery::export(
                input.as_ref(),
                out.as_ref(),
                if cmd == "hardware-ffmpeg" {
                    VideoToolbox
                } else {
                    WebM
                },
            )
        }
        [cmd, input] if cmd == "live" => ff::mp4::live(
            BufReader::new(File::open(input)?),
            BufWriter::new(io::stdout().lock()),
        ),
        [cmd, input] if cmd == "stream" => ff::mp4::stream(
            BufReader::new(File::open(input)?),
            BufWriter::new(io::stdout().lock()),
        ),
        [cmd, input] if cmd == "stream-ffmpeg" => ff::delivery::stream(input.as_ref()),
        [cmd, input, png, output, x, y, width, opacity, start, end] if cmd == "overlay" => {
            let layer = ff::studio::Logo::new(
                Path::new(png),
                (decimal(x)?, decimal(y)?),
                decimal(width)?,
                decimal(opacity)?,
                decimal(start)?..decimal(end)?,
            )?;
            ff::studio::burn(Path::new(input), Path::new(output), layer)
        }
        [cmd, input, output, time, width @ ..] if cmd == "thumbnail" && width.len() <= 1 => {
            let ms = decimal(time)?;
            let width = width.first().map(|v| decimal(v)).transpose()?;
            let format = ff::thumbnail::format(Path::new(output))?;
            let reader = BufReader::new(File::open(input)?);
            create(output, |writer| {
                ff::thumbnail::extract(reader, writer, ms, width, format)
            })
        }
        [cmd, input, output, args @ ..] if cmd == "convert" => convert_video(input, output, args),
        [cmd, input, output, index] if cmd == "decode-audio" => {
            let index = decimal(index)?;
            let reader = BufReader::new(File::open(input)?);
            create(output, |writer| {
                ff::audio::decode_track(reader, writer, index)
            })
        }
        [cmd, input, output] if cmd == "decode-audio" => {
            let reader = BufReader::new(File::open(input)?);
            create(output, |writer| ff::audio::decode(reader, writer))
        }
        [cmd, input, output, args @ ..] if cmd == "audio-edit" => {
            let (opts, rate) = bitrate(args)?;
            ff::audio::process_at(
                &[input.into()],
                Path::new(output),
                Some(audio_options(&opts)?),
                rate,
            )
        }
        [cmd, args @ ..] if cmd == "concat-av" => {
            let (args, rate) = bitrate(args)?;
            let [output, inputs @ ..] = args.as_slice() else {
                return Err(usage());
            };
            if !(2..=64).contains(&inputs.len()) {
                return Err(usage());
            }
            let paths = inputs
                .iter()
                .map(std::path::PathBuf::from)
                .collect::<Vec<_>>();
            ff::audio::process_at(&paths, Path::new(output), None, rate)
        }
        [cmd, input, output] if cmd == "flatten" => {
            let reader = BufReader::new(File::open(input)?);
            create(output, |writer| ff::mp4::flatten(reader, writer))
        }
        [cmd, path] if cmd == "probe" => probe(path),
        [cmd, input, output] if cmd == "remux" => process(input, output, Operation::Remux),
        [cmd, input, output] if cmd == "remux-ffmpeg" => {
            process(input, output, Operation::RemuxFfmpeg)
        }
        [cmd, input, output, fps] if cmd == "invert-video" || cmd == "invert-video-gpu" => {
            let op = Operation::Invert {
                fps: decimal(fps)?,
                gpu: cmd == "invert-video-gpu",
            };
            process(input, output, op)
        }
        [cmd, input, output, start, end, width, height, filters @ ..] if cmd == "edit-native" => {
            let (gray, flip, filters) = parse_filters(filters)?;
            let options = ff::mp4::EditOptions {
                start_ms: decimal(start)?,
                end_ms: decimal(end)?,
                width: decimal(width)?,
                height: decimal(height)?,
                gray,
                flip,
            };
            let input = BufReader::new(File::open(input)?);
            create(output, |writer| {
                ff::mp4::edit_filtered(input, writer, options, filters)
            })
        }
        [cmd, args @ ..] if cmd == "concat-native" => {
            let mute = args.first().is_some_and(|a| a == "--mute");
            let Some((output, paths)) = args[usize::from(mute)..].split_first() else {
                return Err(usage());
            };
            if !(2..=64).contains(&paths.len()) || output.to_string_lossy().starts_with("--") {
                return Err(usage());
            }
            let mut files = paths
                .iter()
                .map(|p| File::open(p).map(BufReader::new))
                .collect::<io::Result<Vec<_>>>()?;
            create(output, |writer| {
                ff::mp4::concat_native(&mut files, writer, mute)
            })
        }
        [cmd, input, output, options @ ..] if cmd == "transcode-native" => {
            let gray = match options {
                [] => false,
                [mode] if mode == "gray" => true,
                _ => return Err(usage()),
            };
            let input = BufReader::new(File::open(input)?);
            create(output, |writer| {
                ff::mp4::transcode_native(input, writer, gray)
            })
        }
        [cmd, input, output] if cmd == "transcode" => process(input, output, Operation::Transcode),
        [cmd, input, output] if cmd == "hflip" => process(input, output, Operation::Hflip),
        [cmd, input, output, track, sample] if cmd == "extract" => {
            let (track, sample) = (decimal(track)?, decimal(sample)?);
            let input = BufReader::new(File::open(input)?);
            create(output, |writer| {
                ff::encode::container::extract(input, writer, track, sample)
            })
        }
        [cmd, input, output, track] if cmd == "decode" => {
            let track = decimal(track)?;
            let input = BufReader::new(File::open(input)?);
            create(output, |writer| {
                ff::encode::container::decode(input, writer, track)
            })
        }
        [cmd, input, output, width, height, fps] if cmd == "encode" => {
            let (width, height, fps) = (decimal(width)?, decimal(height)?, decimal(fps)?);
            let input = BufReader::new(File::open(input)?);
            create(output, |writer| {
                ff::encode::encode(input, writer, width, height, fps)
            })
        }
        [cmd, input, output, start, end, width, height] if cmd == "edit" => {
            let op = Operation::Edit {
                start_ms: decimal(start)?,
                end_ms: decimal(end)?,
                width: decimal(width)?,
                height: decimal(height)?,
            };
            process(input, output, op)
        }
        [cmd, input, output] if cmd == "invert" => {
            convert(input, output, |image| Ok(image.invert()))
        }
        [cmd, input, output] if cmd == "invert-gpu" => {
            convert(input, output, |image| image.invert_gpu())
        }
        [cmd, input, output, start, end] if cmd == "trim" => {
            trim(input, output, decimal(start)?, decimal(end)?)
        }
        [cmd, input, output, width, height] if cmd == "resize" => {
            let (width, height) = (decimal(width)?, decimal(height)?);
            convert(input, output, |image| image.resize(width, height))
        }
        [cmd, input, output] if cmd == "grayscale" => {
            convert(input, output, |image| Ok(image.grayscale()))
        }
        _ => Err(usage()),
    }
}

/// A leading `RIFF` selects WAVE; anything else is read as MP4.
fn probe(path: &OsStr) -> io::Result<()> {
    let mut file = File::open(path)?;
    let mut magic = Vec::with_capacity(4);
    (&mut file).take(4).read_to_end(&mut magic)?;
    file.rewind()?;
    let json = if magic == [0x1a, 0x45, 0xdf, 0xa3] {
        ff::encode::container::probe(BufReader::new(file))?
    } else if magic == b"RIFF" {
        let info = ff::probe(file)?;
        format!(
            r#"{{"format":"wav","codec":"pcm_s16le","sample_rate":{},"channels":{},"frames":{},"duration_ms":{}}}"#,
            info.sample_rate,
            info.channels,
            info.frames,
            info.duration_ms()
        )
    } else {
        ff::mp4::probe(BufReader::new(file))?.json()
    };
    writeln!(io::stdout().lock(), "{json}")
}

fn process(input: &OsStr, output: &OsStr, op: Operation) -> io::Result<()> {
    video::process(Path::new(input), Path::new(output), op)
}

fn trim(input: &OsStr, output: &OsStr, start_ms: u64, end_ms: u64) -> io::Result<()> {
    let input = File::open(input)?;
    create(output, |writer| ff::trim(input, writer, start_ms, end_ms))
}

/// Transforms before creating `output`, so rejected input never touches it.
fn convert(
    input: &OsStr,
    output: &OsStr,
    transform: impl FnOnce(Image) -> io::Result<Image>,
) -> io::Result<()> {
    let image = transform(Image::read(BufReader::new(File::open(input)?))?)?;
    create(output, |writer| image.write(writer))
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
            eprintln!("ff: could not remove partial output: {error}");
        }
    }
    result
}

fn bitrate_kbps(text: &str) -> io::Result<u32> {
    let kbps: u32 = decimal(OsStr::new(text))?;
    if !(1..=ff::quality::MAX_HEVC_KBPS).contains(&kbps) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bitrate must be 1..=200000 kbps",
        ));
    }
    Ok(kbps)
}

/// ASCII digits only: integer `from_str` alone would also accept a leading `+`.
fn decimal<T: FromStr>(arg: &OsStr) -> io::Result<T> {
    arg.to_str()
        .filter(|text| text.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|text| text.parse().ok())
        .ok_or_else(usage)
}

fn parse_filters(args: &[OsString]) -> io::Result<(bool, bool, ff::mp4::Filters)> {
    use ff::mp4::{Filters, Sampling};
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

fn convert_video(input: &OsStr, output: &OsStr, args: &[OsString]) -> io::Result<()> {
    let mut options = ff::encode::ConvertOptions::default();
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
                use ff::encode::Preset;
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
    let reader = BufReader::new(File::open(input)?);
    create(output, |writer| {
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
        if parallel {
            ff::encode::convert_parallel(reader, writer, options, report)
        } else {
            ff::encode::convert(reader, writer, options, report)
        }
    })
}

fn bitrate(args: &[OsString]) -> io::Result<(Vec<OsString>, u32)> {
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
    Ok((rest, rate.unwrap_or(192)))
}
fn audio_options(args: &[OsString]) -> io::Result<ff::audio::Effects> {
    let mut fx = ff::audio::Effects {
        volume: 100,
        fade_in_ms: 0,
        fade_out_ms: 0,
    };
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
            "volume" if n <= 400 => fx.volume = n,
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
        "usage:\n\
 ff --version\n\
 ff decode-hevc IN.mp4 OUT.yuv 8|10\n\
 ff decode-hevc-rust IN.mp4 OUT.yuv 8|10 [track]\n\
 ff tonemap-pq IN.mp4 OUT.yuv [track]\n\
 ff ts IN.mp4 OUT.ts | ff send IN.mp4 URL [retries]\n\
 ff gop IN.mp4 OUT.mp4 1..8 [compact]\n\
 ff resize-gpu IN.yuv OUT.yuv SW SH DW DH\n\
 ff crf-ffmpeg IN.mp4 OUT.mp4 0..51\n\
 ff hevc-mp4 IN.mp4 OUT.mp4 bitrate=KBPS (1..=200000) | ff hevc-mp4 IN.mp4 OUT.mp4 QP [quality|balanced|adaptive|efficient|dense|dense-parallel|archive|lean|motion [THREADS 1..3]] | ff crf IN.mp4 OUT.mp4 FACTOR [fast|compact|motion [THREADS 1..3]]\n\
 ff main10 IN.mp4 OUT.mp4 sdr|pq\n\
 ff filter-gpu IN.mp4 OUT.mp4 WIDTH HEIGHT BRIGHTNESS CONTRAST\n\
 ff encode-hevc-rust IN.mp4 OUT.hevc QP\n\
 ff adjust-gpu IN.mp4 OUT.mp4 BRIGHTNESS CONTRAST\n\
 ff send-ffmpeg IN.mp4 rtmp://host/app/key|srt://host:port\n\
 ff batch JOBS NEW_DIR IN.mp4 ...\n\
 ff import IN.mkv|IN.webm OUT.mp4 [mute]\n\
 ff hls|dash IN NEW_DIR\n\
 ff -i IN -c copy OUT | ff -i IN -c:v h264_videotoolbox|hevc_videotoolbox OUT\n\
 ff -i IN [-vf negate@0-500,hflip,format=gray] [-threads N] [-r FPS] [-an] [-qp 0..51] [-preset fast|medium|slow] [-c:v h264] [-c:a copy] OUT\n\
 ff hevc IN OUT\n\
 ff import-ffmpeg|nvenc-ffmpeg|qsv-ffmpeg|amf-ffmpeg|hevc-ffmpeg IN OUT\n\
 ff hevc-nvenc-ffmpeg|hevc-qsv-ffmpeg|hevc-amf-ffmpeg IN OUT\n\
 ff hls-ffmpeg|dash-ffmpeg IN NEW_DIR\n\
         ff overlay IN PNG OUT X Y WIDTH OPACITY START_MS END_MS\n\
         ff transition A B OUT MS fade|wipeleft|slideright\n\
         ff hardware IN OUT.mp4 [low-delay] | ff webm IN OUT.webm [1..8] | ff stream IN > OUT.mp4 | ff live IN > OUT.mp4\n\
         ff transition-ffmpeg A B OUT MS fade|wipeleft|slideright\n\
         ff hardware-ffmpeg IN OUT.mp4 | ff webm-ffmpeg IN OUT.webm | ff stream-ffmpeg IN > OUT.mp4\n\
         ff y4m IN > OUT.y4m\n\
         ff subtitle IN SRT FONT OUT SIZE\n\
         ff mix OUT.wav INPUT [SECOND]\n\
         ff thumbnail <in.mp4> <out.png|jpg|webp|gif> <time_ms> [width]\n\
         ff convert <in.mp4> <out.mp4> [fps=1..120] [audio=index|mute] [gray] [hflip] [parallel] [cabac] [qp=0..51|bitrate=kbps] [preset=fast|balanced|quality] [--progress] [cancel-file=path]\n\
         ff flatten <fragmented.mp4> <output.mp4>\n\
         ff probe <file.wav|file.mp4|file.mkv|file.webm>\n\
         ff trim <input.wav> <output.wav> <start_ms> <end_ms>\n\
         ff remux <input.mp4> <output.mp4>\n\
         ff remux-ffmpeg <input.mp4> <output.mp4>\n\
         ff invert-video <input.mp4> <output.mp4> <fps 1..=120>\n\
         ff invert-video-gpu <input.mp4> <output.mp4> <fps 1..=120>\n\
         ff edit-native <input.mp4> <output.mp4> <start_ms> <end_ms> <width> <height> [crop=x,y,w,h] [rotate=degrees] [bilinear|bicubic] [threads=1..8] [brightness=n] [contrast=n] [saturation=n] [hflip] [gray]\n\
         ff decode-audio <input.mp4|input.m4a> <output.pcm> [audio_index]\n\
         ff audio-edit <input.mp4> <output.mp4> [bitrate=64..256] [volume=0..400|mute] [fade-in=ms] [fade-out=ms]\n\
         ff concat-av [bitrate=64..256] <output.mp4> <first.mp4> <second.mp4> ...\n\
         ff concat-native [--mute] <output.mp4> <first.mp4> <second.mp4> ...\n\
         ff transcode-native <input.mp4> <output.mp4> [gray]\n\
         ff transcode <input.mp4> <output.mp4>\n\
         ff hflip <input.mp4> <output.mp4>\n\
         ff extract <input.mp4|input.mkv|input.webm> <output> <track> <sample>  (zero-based indices)\n\
         ff decode <input.mp4|input.mkv|input.webm> <output.yuv> <track>  (zero-based index, raw yuv420p frames)\n\
         ff encode <input.yuv> <output.mp4> <width> <height> <fps>  (raw yuv420p frames, even 16..=4096, fps 1..=120)\n\
         ff edit <input.mp4> <output.mp4> <start_ms> <end_ms> <width> <height>  (scale, grayscale)\n\
         ff resize <input.bmp> <output.bmp> <width> <height>\n\
         ff grayscale <input.bmp> <output.bmp>\n\
         ff invert <input.bmp> <output.bmp>\n\
         ff invert-gpu <input.bmp> <output.bmp>",
    )
}

fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ff: {error}");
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
            &["transcode", "in", "out", "extra"],
            &["edit", "in", "out", "0", "1", "2"],
            &["invert", "in"],
            &["invert-gpu", "in", "out", "extra"],
            &["invert_gpu", "in", "out"],
            &["remux-ffmpeg", "in"],
            &["invert-video", "in", "out"],
            &["invert-video-gpu", "in", "out", "25", "extra"],
            &["extract", "in", "out", "0"],
            &["hflip", "in", "out", "extra"],
            &["decode", "in", "out"],
            &["decode", "in", "out", "0", "extra"],
            &["encode", "in", "out", "16", "16"],
            &["encode", "in", "out", "16", "16", "5", "extra"],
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
    fn rejects_bad_fps_before_opening_input() {
        for cmd in ["invert-video", "invert-video-gpu"] {
            for bad in ["", "+1", "-1", "1.0", "4294967296"] {
                let args = [cmd, "missing.mp4", "out.mp4", bad];
                assert!(error_of(&args).starts_with("usage"), "{args:?}");
            }
            for bad in ["0", "121"] {
                let args = [cmd, "missing.mp4", "out.mp4", bad];
                assert_eq!(error_of(&args), "fps must be 1..=120", "{args:?}");
            }
        }
    }

    #[test]
    fn rejects_bad_hevc_bitrate_before_opening_input() {
        for bad in ["", "+1", "-1", " 1", "1.0", "0x1", "4294967296"] {
            let arg = format!("bitrate={bad}");
            let args = ["hevc-mp4", "missing.mp4", "out.mp4", arg.as_str()];
            assert!(error_of(&args).starts_with("usage"), "{args:?}");
        }
        for bad in ["0", "200001"] {
            let arg = format!("bitrate={bad}");
            let args = ["hevc-mp4", "missing.mp4", "out.mp4", arg.as_str()];
            let message = error_of(&args);
            assert_eq!(message, "bitrate must be 1..=200000 kbps", "{args:?}");
        }
    }

    #[test]
    fn rejects_hevc_bitrate_with_extra_arguments_or_other_commands() {
        for args in [
            &["hevc-mp4", "in", "out", "28", "bitrate=100"][..],
            &["hevc-mp4", "in", "out", "bitrate=100", "dense"],
            &["crf", "in", "out", "bitrate=100"],
        ] {
            assert!(error_of(args).starts_with("usage"), "{args:?}");
        }
    }

    #[test]
    fn routes_valid_hevc_bitrate_to_the_filesystem() {
        for kbps in ["bitrate=1", "bitrate=200000"] {
            let args = ["hevc-mp4", "missing.mp4", "out.mp4", kbps].map(OsString::from);
            assert_eq!(run(&args).unwrap_err().kind(), io::ErrorKind::NotFound);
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
            &["transcode", "missing.mp4", "out.mp4"],
            &["edit", "missing.mp4", "out.mp4", "0", "1", "2", "2"],
            &["invert", "missing.bmp", "out.bmp"],
            &["invert-gpu", "missing.bmp", "out.bmp"],
            &["remux-ffmpeg", "missing.mp4", "out.mp4"],
            &["invert-video", "missing.mp4", "out.mp4", "1"],
            &["invert-video-gpu", "missing.mp4", "out.mp4", "120"],
            &["extract", "missing.mp4", "out", "0", "0"],
            &["hflip", "missing.mp4", "out.mp4"],
            &["decode", "missing.mp4", "out.yuv", "0"],
            &["encode", "missing.yuv", "out.mp4", "16", "16", "5"],
        ] {
            assert!(!error_of(args).starts_with("usage"), "{args:?}");
        }
    }
}
