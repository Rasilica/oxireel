# Guide

English | [한국어](usage.ko.md)

oxireel never needs FFmpeg. It does not overwrite existing files, and when something fails it
removes the unfinished output. Run `oxireel` without arguments to list every command and option.

## Start with convert

`convert` turns a recording or download into a constant-rate H.264 and AAC-LC MP4. The other
commands expect such a file and check it strictly, so convert first. Only `probe`, `thumbnail`,
`flatten`, `remux` and the development commands take originals directly.

```sh
oxireel convert phone.mov clean.mp4
oxireel convert movie.mkv clean.mp4 qp=24
oxireel convert variable.mp4 fixed.mp4 fps=30 audio=1 hflip --progress
```

| Option | Meaning | MKV, WebM |
|---|---|---|
| `mute` | Leave out the sound. | yes |
| `gray` | Black and white. | yes |
| `qp=0..51` | Quality. Lower looks better and is larger. The default is 26. | yes |
| `bitrate=KBPS` | Average bitrate instead of a quality. Not together with `qp`. | yes |
| `preset=fast\|balanced\|quality` | Slower presets make smaller files. The default is `fast`. | yes |
| `cabac` | Smaller but slower, using the H.264 Main profile. | yes |
| `--progress` | Print finished and total frames to standard error. | yes |
| `cancel-file=PATH` | Stop as soon as this file exists. It is not deleted. | yes |
| `fps=1..120` | Output frame rate. | no |
| `audio=INDEX` | Which audio track to use, counting audio tracks from 0. | no |
| `hflip` | Mirror left and right. | no |
| `parallel` | Decode on a second thread, using more memory. | no |

### MP4 and MOV

- Video: H.264 and HEVC in 8 and 10 bits, 4:2:0. PQ and HLG are tone-mapped to BT.709 SDR. Dolby
  Vision metadata is not used. There must be exactly one video track. Subtitle and metadata tracks
  are ignored.
- Sound: AAC-LC in mono or stereo. When it starts with the picture and its length is within one
  output frame, the packets are copied. Otherwise it is encoded again as 48 kHz stereo at 192 kbps
  with silence in the gaps. If the sound is longer, the last picture stays until it ends.
- Edit lists may delay the start and trim to one range. What was trimmed is left out of the output.
  Lists that join two or more ranges are refused.
- Rotation in steps of 90 degrees is applied to the picture.
- Fragmented MP4 needs `flatten` first.

### MKV and WebM

- Video: H.264, VP8, VP9 and AV1 in 8 bits, 4:2:0. HEVC, 10-bit video and changes of resolution are
  not supported.
- Sound: one track of AAC-LC (mono or stereo), AC-3, E-AC-3 or Opus. AAC-LC that lines up with the
  picture is copied. Everything else is placed at its time and encoded as 48 kHz stereo AAC, at
  128 kbps for Opus and 192 kbps for the rest. 5.1 is mixed to stereo without the bass channel.
- Sound that cannot be used is reported before the video is encoded. `mute` takes only the picture.
- Subtitles and attachments are left out.

### Uneven frame times

Without `fps`, the usual frame rate closest to the median distance between frames is used. A frame
is repeated or dropped only when it would be shown more than 3/4 of a frame off, so slightly
unsteady timestamps do not make motion stutter.

## Edit

### edit: cut, resize, rotate, color

```sh
oxireel edit in.mp4 clip.mp4 400 1200 640 360
oxireel edit in.mp4 portrait.mp4 0 1000 360 640 crop=0,0,320,180 rotate=90 bicubic threads=4 brightness=8
```

The numbers are start and end in milliseconds, then width and height. Frames shown at or after the
start and before the end are kept. Width and height are even, 16 to 4096, and at most 8,294,400
pixels together. A different aspect ratio stretches the picture.

Whatever order you write them in, options apply as crop, rotate, color, resize, mirror.

| Option | Meaning |
|---|---|
| `crop=X,Y,W,H` | Position from the top left and size. All even and inside the picture. |
| `rotate=90` | Clockwise by 0, 90, 180 or 270 degrees. |
| `bilinear`, `bicubic` | How to resize. The default is nearest neighbor. |
| `brightness=8` | −255 to 255, default 0 |
| `contrast=110`, `saturation=95` | 0 to 300 percent, default 100 |
| `hflip`, `gray` | Mirror, black and white |
| `threads=4` | Threads for resizing, 1 to 8, default 1 |

AAC packets are copied for the chosen range and trimmed by the times stored in the MP4. A little
sound from just outside the range can remain in the file, so do not rely on this to erase private
speech.

### concat: join

```sh
oxireel concat joined.mp4 intro.mp4 main.mp4 ending.mp4
oxireel concat silent.mp4 a.mp4 b.mp4 mute
```

The output comes first, then 2 to 64 clips in order. Size and frame rate must match. Clips without
sound get silence. `mute` writes no audio track, and `bitrate=64..256` sets the audio bitrate
(default 192 kbps).

### transition: join with an effect

```sh
oxireel transition a.mp4 b.mp4 joined.mp4 500 fade
```

The effect is `fade`, `wipeleft` or `slideright`. It lasts up to 60 seconds, given in milliseconds,
and must be shorter than both clips. Size and frame rate must match, and either both clips have
sound or neither does.

### subtitle: draw captions

```sh
oxireel subtitle in.mp4 en.srt /System/Library/Fonts/Helvetica.ttc out.mp4 28
```

Takes an SRT file in UTF-8, a font file and a size of 1 to 512 pixels, and draws at the bottom of
the picture. Lines are not wrapped. Overlapping times and scripts whose letters join, such as
Arabic, are not supported. Characters missing from the font and text larger than the picture are
errors.

### overlay: add a logo

```sh
oxireel overlay in.mp4 logo.png out.mp4 8 8 96 75 400 1800
```

The numbers are left, top, width (1 to 4096 pixels), opacity in percent, then start and end in
milliseconds. The logo must fit inside the picture.

### audio-edit: volume and fades

```sh
oxireel audio-edit in.mp4 soft.mp4 volume=50 fade-in=300 fade-out=500 bitrate=128
```

Copies the picture and encodes only the sound. Volume is 0 to 400 percent and can distort when
raised far. `mute` equals volume 0 and keeps a silent track.

## Export

### compress: a smaller file with HEVC

```sh
oxireel compress in.mp4 small.mp4
oxireel compress in.mp4 smaller.mp4 qp=32
```

`qp` is 0 to 51, default 28. Higher is smaller and looks worse. Sound is copied. From 1280×720 up,
parts of the video are processed at once when it has enough keyframes.

The editing commands do not take HEVC, so compress last.

### webm: AV1 and Opus

```sh
oxireel webm in.mp4 out.webm 4
```

The last number is threads, 1 to 8, default 1. Sound needs about 192 KB of temporary disk space per
second.

### thumbnail: one picture

```sh
oxireel thumbnail in.mp4 cover.jpg 1500 320
```

Saves the picture shown at a time in milliseconds from H.264 or HEVC in MP4 or MOV, as PNG, JPEG,
WebP or GIF. Without a width it keeps the original size. Colors are read as BT.601 limited range and
can be slightly off for other video.

### hls, dash: split for streaming

```sh
oxireel hls in.mp4 new-hls
oxireel dash in.mp4 new-dash
```

Writes one quality into a new folder without encoding again. The playlist is `index.m3u8` or
`index.mpd`. It splits at the first keyframe after two seconds, so distant keyframes make long
segments.

## Inspect and repair

```sh
oxireel probe in.mkv                    # tracks and duration as JSON
oxireel remux in.mp4 faststart.mp4      # move the index to the front
oxireel flatten fragmented.mp4 out.mp4  # fragmented MP4 to ordinary MP4
```

None of these encode again. `flatten` drops the original edit list.

## For development

```sh
oxireel decode in.mp4 frames.yuv 0              # track. 8-bit YUV 4:2:0 in display order
oxireel encode frames.yuv out.mp4 320 180 25    # width, height, frame rate
oxireel decode-audio in.mp4 out.pcm             # 48 kHz stereo, 16-bit little endian
oxireel extract in.mp4 packet.bin 0 10          # track, packet. The compressed data as stored
```

`decode` and `extract` also take MKV and WebM. All numbers count from 0. `decode` ignores edit lists
and rotation.

## Limits

- One million frames per track and 16 MiB per compressed frame.
- Encoding takes sides of 16 to 4096 pixels and at most 8,294,400 pixels, which is 4K UHD.
- Encrypted files are not supported.

## Rust library

See the [README](../README.md#use-it-as-a-library) for a first program. Returning an error from the
progress callback stops the conversion. If you pass your own output stream, remove the unfinished
output yourself after an error.

`studio::Project` draws several layers, such as a logo and captions, in one pass. Try the
[example](../examples/compose.rs):

```sh
cargo run --release --example compose -- in.mp4 logo.png en.srt font.ttf out.mp4
cargo doc --no-deps --open
```
