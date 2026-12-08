#!/bin/bash
# Sign a built extension and produce the file DuckDB installs.
#
# Usage: sign-extension.sh <extension-file> <private-key.pem> <output.gz>
#
# A DuckDB extension ends with 256 bytes of metadata followed by a 256-byte RSA
# signature covering a chunked SHA-256 of every byte before it. Our metadata step
# already writes a 256-byte zero placeholder for the signature, so signing means
# overwriting that placeholder: appending a second 256-byte block would move the
# footer and DuckDB answers "The metadata at the end of the file is invalid".
# The published file is the signed binary, gzipped.

set -euo pipefail

if [[ $# -ne 3 ]]; then
    echo "usage: $0 <extension-file> <private-key.pem> <output.gz>" >&2
    exit 2
fi

ext=$1
key=$2
out=$3
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

if [[ ! -f "$ext" ]]; then
    echo "missing extension: $ext" >&2
    exit 1
fi
if [[ ! -f "$key" ]]; then
    echo "missing private key: $key" >&2
    exit 1
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/sign-extension.XXXXXX")
trap 'rm -rf "$work"' EXIT

size=$(stat -c %s "$ext")
if [[ "$size" -le 512 ]]; then
    echo "$ext is $size bytes, too small to carry a DuckDB footer" >&2
    exit 1
fi
head -c $((size - 256)) "$ext" > "$work/body"

# pkeyutl with digest:sha256 signs the SHA-256 of the input, which is exactly the
# 32-byte composite hash DuckDB computes over the same bytes.
"$script_dir/compute-extension-hash.sh" "$work/body" > "$work/hash.bin"
openssl pkeyutl -sign -in "$work/hash.bin" -inkey "$key" -pkeyopt digest:sha256 -out "$work/sig.bin"

sig_size=$(stat -c %s "$work/sig.bin")
if [[ "$sig_size" -ne 256 ]]; then
    echo "signature is $sig_size bytes, expected 256 (RSA-2048)" >&2
    exit 1
fi

cp "$work/body" "$work/signed"
cat "$work/sig.bin" >> "$work/signed"
# -n keeps the gzip header free of a timestamp, so the same input gives the
# same bytes on every machine.
gzip -9 -n -c "$work/signed" > "$out"

echo "signed: $ext"
echo "body: $((size - 256)) bytes, signature: 256 bytes"
echo "output: $out ($(stat -c %s "$out") bytes)"
echo "sha256: $(sha256sum "$out" | cut -d' ' -f1)"
