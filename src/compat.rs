use super::{create, decimal, usage};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufReader},
};

struct Step<'a> {
    name: &'a str,
    start: u64,
    end: u64,
}
fn parse(spec: &str) -> io::Result<Vec<Step<'_>>> {
    if spec.len() > 1024 {
        return Err(usage());
    }
    spec.split(',')
        .enumerate()
        .map(|(i, item)| {
            let (name, range) = item
                .split_once('@')
                .map_or((item, None), |(k, v)| (k, Some(v)));
            if i >= 16 || !matches!(name, "negate" | "hflip" | "format=gray") {
                return Err(usage());
            }
            let (start, end) = if let Some(r) = range {
                let (a, b) = r.split_once('-').ok_or_else(usage)?;
                (decimal(OsStr::new(a))?, decimal(OsStr::new(b))?)
            } else {
                (0, u64::MAX)
            };
            if start >= end {
                return Err(usage());
            }
            Ok(Step { name, start, end })
        })
        .collect()
}

fn negate(data: &mut [u8], threads: usize) -> io::Result<()> {
    if threads == 1 || data.len() < 262144 {
        return ff::frames::invert(data, false);
    }
    let size = data.len().div_ceil(threads);
    std::thread::scope(|s| {
        let mut jobs = Vec::new();
        for part in data.chunks_mut(size) {
            jobs.push(
                std::thread::Builder::new()
                    .spawn_scoped(s, move || ff::frames::invert(part, false))?,
            );
        }
        for job in jobs {
            job.join()
                .map_err(|_| io::Error::other("filter worker failed"))??;
        }
        Ok(())
    })
}

fn paint(
    steps: &[Step<'_>],
    threads: usize,
    t: u64,
    w: usize,
    h: usize,
    data: &mut [u8],
) -> io::Result<()> {
    let (y, c) = data.split_at_mut(w * h);
    for step in steps.iter().filter(|f| f.start <= t && t < f.end) {
        match step.name {
            "negate" => negate(y, threads)?,
            "format=gray" => c.fill(128),
            "hflip" => {
                for row in y.chunks_exact_mut(w).chain(c.chunks_exact_mut(w / 2)) {
                    row.reverse()
                }
            }
            _ => return Err(usage()),
        }
    }
    Ok(())
}

pub(super) fn run(input: &OsStr, args: &[OsString]) -> io::Result<()> {
    let (output, mut rest) = args.split_last().ok_or_else(usage)?;
    if output.to_string_lossy().starts_with('-') {
        return Err(usage());
    }
    if let [flag, codec] = rest
        && flag == "-c:v"
    {
        if codec == "h264_videotoolbox" {
            return ff::hardware::export(input.as_ref(), output.as_ref());
        }
        if codec == "hevc_videotoolbox" {
            return ff::hardware::export_hevc(input.as_ref(), output.as_ref());
        }
    }
    let mut opts = ff::encode::ConvertOptions::default();
    let mut steps = Vec::new();
    let mut threads = 1;
    let mut seen = std::collections::HashSet::new();
    while let Some((key, tail)) = rest.split_first() {
        if !seen.insert(key) {
            return Err(usage());
        }
        if key == "-an" {
            opts.mute = true;
            rest = tail;
            continue;
        }
        let (value, next) = tail.split_first().ok_or_else(usage)?;
        rest = next;
        match key.to_str() {
            Some("-vf") => steps = parse(value.to_str().ok_or_else(usage)?)?,
            Some("-qp") => opts.qp = Some(decimal(value)?),
            Some("-preset") => {
                opts.preset = Some(match value.to_str() {
                    Some("fast") => ff::encode::Preset::Fast,
                    Some("medium") => ff::encode::Preset::Balanced,
                    Some("slow") => ff::encode::Preset::Quality,
                    _ => return Err(usage()),
                })
            }
            Some("-r") => opts.fps = Some(decimal(value)?),
            Some("-threads") => threads = decimal(value)?,
            Some("-c:v") if value == "h264" => {}
            Some("-c:a") if value == "copy" => {}
            _ => return Err(usage()),
        }
    }
    if !(1..=16).contains(&threads) || opts.mute && seen.iter().any(|k| k.as_os_str() == "-c:a") {
        return Err(usage());
    }
    let reader = BufReader::new(File::open(input)?);
    create(output, |writer| {
        if steps.is_empty() {
            return ff::encode::convert(reader, writer, opts, |_, _| Ok(()));
        }
        ff::encode::render(
            reader,
            writer,
            opts,
            |_, _| Ok(()),
            |t, w, h, data| paint(&steps, threads, t, w as usize, h as usize, data),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uneven_parallel_tail() {
        let mut b = vec![14; 262147];
        negate(&mut b, 4).unwrap();
        assert!(b.iter().all(|&x| x == 241));
    }
    #[test]
    fn planes() {
        let mut data = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        paint(&parse("hflip").unwrap(), 1, 0, 4, 2, &mut data).unwrap();
        assert_eq!(data, [4, 3, 2, 1, 8, 7, 6, 5, 10, 9, 12, 11]);
    }
}
