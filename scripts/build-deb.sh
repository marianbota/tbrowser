#!/usr/bin/env bash
set -euo pipefail

if [[ $# -lt 2 || $# -gt 3 ]]; then
  echo "Usage: $0 <binary_path> <deb_arch> [output_dir]" >&2
  exit 1
fi

BINARY_PATH="$1"
DEB_ARCH="$2"
OUT_DIR="${3:-dist}"

if [[ ! -f "$BINARY_PATH" ]]; then
  echo "Error: binary not found at '$BINARY_PATH'" >&2
  exit 1
fi

case "$DEB_ARCH" in
  amd64|arm64|i386|armhf) ;;
  *)
    echo "Error: unsupported Debian architecture '$DEB_ARCH' (expected: amd64, arm64, i386, armhf)" >&2
    exit 1
    ;;
esac

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="$(awk '
  /^\[package\]/ { in_pkg=1; next }
  /^\[/ { in_pkg=0 }
  in_pkg && /^version[[:space:]]*=/ {
    gsub(/.*=[[:space:]]*"/, "")
    gsub(/".*/, "")
    print
    exit
  }
' "$REPO_ROOT/Cargo.toml")"

if [[ -z "$VERSION" ]]; then
  echo "Error: could not parse [package].version from $REPO_ROOT/Cargo.toml" >&2
  exit 1
fi

PKG_NAME="tbrowser"
DEB_FILE="${OUT_DIR}/${PKG_NAME}_${VERSION}_${DEB_ARCH}.deb"

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

mkdir -p \
  "$STAGE/DEBIAN" \
  "$STAGE/usr/bin" \
  "$STAGE/usr/share/doc/${PKG_NAME}" \
  "$OUT_DIR"

install -m 0755 "$BINARY_PATH" "$STAGE/usr/bin/${PKG_NAME}"
install -m 0644 "$REPO_ROOT/README.md" "$STAGE/usr/share/doc/${PKG_NAME}/README.md"

cat > "$STAGE/usr/share/doc/${PKG_NAME}/copyright" <<'EOF'
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: tbrowser
Source: https://github.com/marianbota/tbrowser

Files: *
Copyright: 2026 Marian Bota
License: MIT

License: MIT
 Permission is hereby granted, free of charge, to any person obtaining a copy
 of this software and associated documentation files (the "Software"), to deal
 in the Software without restriction, including without limitation the rights
 to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
 copies of the Software, and to permit persons to whom the Software is
 furnished to do so, subject to the following conditions:
 .
 The above copyright notice and this permission notice shall be included in all
 copies or substantial portions of the Software.
 .
 THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
 IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
 FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
 AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
 LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
 OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
 SOFTWARE.
EOF
chmod 0644 "$STAGE/usr/share/doc/${PKG_NAME}/copyright"

INSTALLED_SIZE="$(du -sk "$STAGE/usr" | awk '{print $1}')"

cat > "$STAGE/DEBIAN/control" <<EOF
Package: ${PKG_NAME}
Version: ${VERSION}
Section: web
Priority: optional
Architecture: ${DEB_ARCH}
Installed-Size: ${INSTALLED_SIZE}
Maintainer: Marian Bota <marian.bota@gmail.com>
Homepage: https://github.com/marianbota/tbrowser
Depends: libc6, libxkbcommon0, xkb-data
Recommends: chromium | firefox | firefox-esr | epiphany-browser
Description: Terminal-native Wayland web browser wrapper (KGP and Sixel)
 Tbrowser embeds a private, headless Wayland compositor and launches an
 unmodified desktop browser (Chromium, Firefox, or Epiphany) inside it,
 rendering the browser window directly into a terminal emulator using
 the Kitty Graphics Protocol (KGP) or Sixel.
EOF

(
  cd "$STAGE"
  find usr -type f | LC_ALL=C sort | xargs md5sum > DEBIAN/md5sums
)
chmod 0644 "$STAGE/DEBIAN/control" "$STAGE/DEBIAN/md5sums"

rm -f "$DEB_FILE"

if command -v dpkg-deb >/dev/null 2>&1; then
  dpkg-deb --build --root-owner-group "$STAGE" "$DEB_FILE"
else
  WORK="$(mktemp -d)"
  trap 'rm -rf "$STAGE" "$WORK"' EXIT

  printf '2.0\n' > "$WORK/debian-binary"
  tar --owner=0 --group=0 -C "$STAGE/DEBIAN" -czf "$WORK/control.tar.gz" .
  tar --owner=0 --group=0 -C "$STAGE" -czf "$WORK/data.tar.gz" ./usr
  ar rcs "$DEB_FILE" "$WORK/debian-binary" "$WORK/control.tar.gz" "$WORK/data.tar.gz"
fi

echo "Built $DEB_FILE"
