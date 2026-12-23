#!/bin/sh
# Run from the project root. Creates an unsigned local bundle.
set -eu
test "$(uname -s)" = Darwin
cargo build --release --locked
version=$(target/release/oxireel --version | awk '{print $2}')
name="oxireel-$version-macos-$(uname -m)"
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir -p "$root/$name/bindings" target/dist
cp target/release/oxireel LICENSE README.md docs/usage.md docs/usage.ko.md examples/compat.py "$root/$name/"
cp vendor/nanocodec-encoder/LICENSE "$root/$name/nanocodec-encoder-LICENSE"
cp vendor/nanocodec-encoder/THIRD_PARTY.md "$root/$name/nanocodec-encoder-THIRD_PARTY.md"
cp bindings/oxireel.h bindings/oxireel.js bindings/oxireel.py bindings/README.md "$root/$name/bindings/"
COPYFILE_DISABLE=1 tar -C "$root" -czf "target/dist/$name.tar.gz" "$name"
(cd target/dist && shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256" && shasum -a 256 -c "$name.tar.gz.sha256")
