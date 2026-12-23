#!/bin/sh
# Run from the project root. Creates an unsigned local bundle.
set -eu
test "$(uname -s)" = Darwin
cargo build --release --locked
version=$(target/release/ff --version | awk '{print $2}')
name="ff-$version-macos-$(uname -m)"
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir -p "$root/$name/bindings" target/dist
cp target/release/ff docs/usage.ko.md docs/davis-hevc-13.5.json docs/davis-hevc-13.6.json \
    docs/davis-hevc-13.7.json docs/davis-hevc-13.8.json docs/davis-hevc-13.9.json \
    docs/hevc-14.0.json docs/hevc-15.0.json docs/hevc-15.1.json examples/hevc_delta.py \
    docs/hevc-16.0.json docs/hevc-17.0.json docs/hevc-18.0.json docs/hevc-19.0.json docs/hevc-20.0.json docs/hevc-21.0.json docs/hevc-22.0.json docs/hevc-23.0.json examples/hevc_speed.py examples/benchmark.sh examples/matched.py \
    examples/davis.py examples/corpus.py examples/hevc_metrics.py examples/compat.py "$root/$name/"
cp vendor/nanocodec-encoder/LICENSE "$root/$name/nanocodec-encoder-LICENSE"
cp vendor/nanocodec-encoder/THIRD_PARTY.md "$root/$name/nanocodec-encoder-THIRD_PARTY.md"
cp bindings/ff.h bindings/ff.js bindings/ff.py bindings/README.md "$root/$name/bindings/"
COPYFILE_DISABLE=1 tar -C "$root" -czf "target/dist/$name.tar.gz" "$name"
(cd target/dist && shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256" && shasum -a 256 -c "$name.tar.gz.sha256")
