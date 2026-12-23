#!/usr/bin/env bash
# Builds the Release files into dist/: Windows_Install.exe (from this folder's
# Go program) and Linux_Install.sh (install.sh). Needs Go 1.22 or later; no C compiler.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
# The Release's names carry the version: build.sh v1.0.1
ver=${1:?usage: build.sh VERSION   (for example v1.0.1)}
win="Windows_Install_V${ver#v}.exe"
lin="Linux_Install_V${ver#v}.sh"
rm -rf "$root/dist"; mkdir -p "$root/dist"
cd "$here"
GOOS=windows GOARCH=amd64 CGO_ENABLED=0 go build -trimpath -ldflags "-s -w -X main.version=${ver}" -o "$root/dist/$win" .
install -m 755 "$root/install.sh" "$root/dist/$lin"
( cd "$root/dist" && sha256sum "$win" "$lin" > SHA256SUMS )
ls -l "$root/dist"
