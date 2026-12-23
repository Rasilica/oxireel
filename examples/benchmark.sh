#!/bin/sh
# macOS, 8-bit CFR AVC/AAC MP4, no rotation. Run from repository root.
set -eu
input=${1:?pass a local AVC MP4}
ff=${FF_BIN:-target/release/ff}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
measure() {
  label=$1
  shift
  /usr/bin/time -l "$@" 2>"$tmp/$label.time" || {
    cat "$tmp/$label.time" >&2
    exit 1
  }
  ffmpeg -hide_banner -nostdin -xerror -i "$tmp/$label.mp4" -i "$input" \
    -lavfi '[0:v]setpts=PTS-STARTPTS[a];[1:v]setpts=PTS-STARTPTS[b];[a]split[c][d];[b]split[e][f];[c][e]ssim;[d][f]psnr' \
    -an -f null - 2>"$tmp/$label.quality"
  printf '%s ' "$label"
  awk '/ real /{printf "wall=%ss ",$1} /maximum resident set size/{printf "rss=%.1fMiB ",$1/1048576}' "$tmp/$label.time"
  printf 'bytes=%s ' "$(stat -f %z "$tmp/$label.mp4")"
  awk '/PSNR y:/{split($0,a,"average:");split(a[2],b," ");printf "PSNR=%s ",b[1]}' "$tmp/$label.quality"
  grep 'SSIM Y:' "$tmp/$label.quality" | sed 's/^.*All:/SSIM=/'
}
for n in 1 2 3; do
  measure "ff$n" "$ff" convert "$input" "$tmp/ff$n.mp4"
  measure "parallel$n" "$ff" convert "$input" "$tmp/parallel$n.mp4" parallel
  measure "gop1-$n" "$ff" gop "$input" "$tmp/gop1-$n.mp4" 1
  measure "gop4-$n" "$ff" gop "$input" "$tmp/gop4-$n.mp4" 4
  cmp "$tmp/gop1-$n.mp4" "$tmp/gop4-$n.mp4"
  measure "compact$n" "$ff" gop "$input" "$tmp/compact$n.mp4" 4 compact
  measure "cabac$n" "$ff" convert "$input" "$tmp/cabac$n.mp4" parallel cabac
  measure "small$n" "$ff" convert "$input" "$tmp/small$n.mp4" parallel qp=30
  cmp "$tmp/ff$n.mp4" "$tmp/parallel$n.mp4"
  measure "crf$n" "$ff" crf "$input" "$tmp/crf$n.mp4" 23
  measure "hevc$n" "$ff" hevc-mp4 "$input" "$tmp/hevc$n.mp4" 28
  measure "x265$n" ffmpeg -nostdin -v error -i "$input" -map 0:v:0 -map '0:a:0?' -c:v libx265 -preset medium -qp 28 -c:a copy "$tmp/x265$n.mp4"
  measure "x264$n" ffmpeg -nostdin -v error -i "$input" -map 0:v:0 -map '0:a:0?' -c:v libx264 -preset medium -crf 23 -c:a copy "$tmp/x264$n.mp4"
done
