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
cp target/release/ff LICENSE README.md docs/usage.ko.md examples/compat.py "$root/$name/"
cp vendor/nanocodec-encoder/LICENSE "$root/$name/nanocodec-encoder-LICENSE"
cp vendor/nanocodec-encoder/THIRD_PARTY.md "$root/$name/nanocodec-encoder-THIRD_PARTY.md"
cp bindings/ff.h bindings/ff.js bindings/ff.py bindings/README.md "$root/$name/bindings/"
COPYFILE_DISABLE=1 tar -C "$root" -czf "target/dist/$name.tar.gz" "$name"
(cd target/dist && shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256" && shasum -a 256 -c "$name.tar.gz.sha256")
