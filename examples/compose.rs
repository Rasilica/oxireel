//! Combine a logo and subtitles in one native pass.
use oxireel::{
    studio::{Logo, Project},
    subtitles::Subtitles,
};
use std::{env, fs, io};

fn main() -> io::Result<()> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    let [input, png, srt, font, output] = args.as_slice() else {
        return Err(io::Error::other("expected IN PNG SRT FONT OUT"));
    };
    let logo = Logo::new(png.as_ref(), (8, 8), 64, 80, 0..u64::MAX)?;
    let subtitles = Subtitles::new(&fs::read_to_string(srt)?, fs::read(font)?, 28)?;
    Project::default()
        .with_layer(logo)
        .with_layer(subtitles)
        .export(input.as_ref(), output.as_ref(), |done, total| {
            if done == total {
                eprintln!("Rendered {total} frames");
            }
            Ok(())
        })
}
