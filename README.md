# oxireel

English | [한국어](docs/README.ko.md)

Convert, cut, join and caption video from Rust or the command line. No FFmpeg to install or ship,
and no GPL code.

```console
$ oxireel convert phone.mov clean.mp4                  # MP4, MOV, MKV or WebM in, H.264/AAC MP4 out
$ oxireel edit clean.mp4 clip.mp4 1000 5000 1280 720   # seconds 1 to 5, resized
$ oxireel subtitle clip.mp4 en.srt font.ttf out.mp4 32 # captions drawn into the picture
```

- **Made to be embedded.** One Rust crate, or one program of about 20 MB. MIT, with dependencies
  you can use in a closed-source app.
- **Takes what people have.** HEVC and HDR, rotation, delayed or missing sound,
  uneven frame times, trimmed MOVs, films in MKV with Dolby Digital.
- **Says no instead of guessing.** What it cannot convert correctly is refused with a reason, and
  no half-written file stays behind.

This is a young project. Commands and the Rust API may still change.

## Commands

| | |
|---|---|
| `convert` | Turn a file into a constant-rate H.264/AAC MP4. Do this first: the other commands expect it. |
| `edit` | Cut, crop, rotate, resize, change brightness, contrast and saturation |
| `concat`, `transition` | Join clips, plainly or with a fade, wipe or slide |
| `subtitle`, `overlay` | Draw SRT captions or a PNG logo |
| `audio-edit` | Volume and fades |
| `compress` | HEVC, for a smaller file |
| `webm` | AV1 and Opus |
| `thumbnail` | One picture as PNG, JPEG, WebP or GIF |
| `hls`, `dash` | Split for streaming without re-encoding |
| `probe`, `remux`, `flatten` | Inspect, move the index to the front, join fragments |

Run `oxireel` without arguments for every option, or read the [guide](docs/usage.md).

## Install

Download the program for your system, unpack it and run it in a terminal:

- Mac: [Apple silicon](https://github.com/Rasilica/oxireel/releases/latest/download/oxireel-aarch64-apple-darwin.tar.gz),
  [Intel](https://github.com/Rasilica/oxireel/releases/latest/download/oxireel-x86_64-apple-darwin.tar.gz)
- Windows: [x86-64](https://github.com/Rasilica/oxireel/releases/latest/download/oxireel-x86_64-pc-windows-msvc.zip)
- Linux: [x86-64](https://github.com/Rasilica/oxireel/releases/latest/download/oxireel-x86_64-unknown-linux-musl.tar.gz),
  [ARM64](https://github.com/Rasilica/oxireel/releases/latest/download/oxireel-aarch64-unknown-linux-musl.tar.gz)

The programs are not signed, so the system may stop them at first. On a Mac, run
`xattr -d com.apple.quarantine oxireel` in the unpacked folder. On Windows, choose *More info* and
*Run anyway*.

Or build it. That needs Rust (tested with 1.100.1), a C compiler and CMake. On Linux the result is
a little faster than the download, which is made to run on any distribution:

```sh
cargo install --locked --git https://github.com/Rasilica/oxireel
```

With `--no-default-features` Rust alone is enough. That leaves out AV1, VP9, Opus and the `webm`
command.

## Use it as a library

```toml
[dependencies]
oxireel = { git = "https://github.com/Rasilica/oxireel" }

# Only needed for `compress`: fixes an overflow in the HEVC encoder that very fast motion can cause.
[patch.crates-io]
nanocodec-encoder = { git = "https://github.com/Rasilica/oxireel" }
```

```rust
use std::{fs::File, io::{BufReader, BufWriter}};

fn main() -> std::io::Result<()> {
    let input = BufReader::new(File::open("phone.mov")?);
    let output = BufWriter::new(File::create_new("clean.mp4")?);
    oxireel::encode::convert(input, output, Default::default(), |done, total| {
        println!("{done}/{total}");
        Ok(()) // return an error to cancel
    })
}
```

There are also small wrappers around the program for [Python, Node.js and C](bindings/README.md).

## What it reads

| | |
|---|---|
| MP4, MOV | H.264, HEVC in 8 and 10 bits, PQ and HLG (converted to SDR), AAC-LC in mono and stereo |
| MKV, WebM | H.264, VP8, VP9, AV1 in 8 bits, AAC-LC, AC-3, E-AC-3, Opus |

In tests it converted all of 8 full-length films in MKV and 20 WebM videos. Of 37 MP4 and MOV
files, most of them deliberately awkward samples from FFmpeg's test suite, it converted 24 and
refused the rest. Files straight from many phones and from OBS have not been tried yet, so please
report what fails. [`examples/compat.py`](examples/compat.py) checks a whole folder.

## When FFmpeg is the better choice

- You need other formats, several audio tracks, HEVC in MKV or video above 4K.
- You need the smallest files. At the same PSNR, `compress` wrote 0.97, 1.5 and 1.7 times as much
  as x264 *medium* for three 12-second clips. `convert` alone is meant for editing and writes more.
- You need encoding on the graphics card.

## Tests

```sh
cargo test --release --locked
cargo test --release --locked -- --include-ignored   # also compares with FFmpeg, which must be installed
```

The first set passes on macOS, Windows and Linux. The second has only run on a Mac with Apple
silicon.

## Made with AI

AI models wrote the code, the tests and this README. A person chose the direction and approved what
was published. The numbers above were measured, not estimated.

## License

[MIT](LICENSE). The dependencies are under MIT, BSD, Apache-2.0 and similar licenses, and the
Symphonia audio decoder under MPL-2.0. `vendor/nanocodec-encoder` is a slightly changed copy of
[nanocodec](https://github.com/cribbinsb/nanocodec), BSD-3-Clause.

These licenses cover the code. H.264, HEVC and AAC are also covered by patents, which can matter
when you ship a product.
