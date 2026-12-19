#!/bin/sh
# SPDX-License-Identifier: MIT
# Builds the Debian package (arm64, statically linked).  packaging/build-deb.sh [--revision rev1]
# Needs the aarch64 Rust target and aarch64-linux-gnu-gcc (see .cargo/config.toml).
# Output: dist/ZeroLab_<version>_<revision>_arm64.deb
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
CARGO=${CARGO:-cargo}
REVISION=rev1
while [ $# -gt 0 ]; do
    case "$1" in
        --revision) shift; REVISION=$1 ;;
        *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
    shift
done
VERSION=$("$ROOT/packaging/check-version.sh")
NAME=ZeroLab_${VERSION}_${REVISION}_arm64
STAGE="$ROOT/dist/deb/$NAME"
OUT="$ROOT/dist/$NAME.deb"

("$CARGO" build --release --locked --target aarch64-unknown-linux-gnu -p zerolab-app)
TARGET="$ROOT/target/aarch64-unknown-linux-gnu/release"
for b in zerolab; do
    [ -x "$TARGET/$b" ] || { echo "missing $TARGET/$b" >&2; exit 1; }
done

rm -rf "$STAGE"
install -d -m 755 "$STAGE/DEBIAN" "$STAGE/usr/bin" "$STAGE/usr/share/APPLaunch/applications" "$STAGE/usr/share/APPLaunch/share/images" \
    "$STAGE/usr/share/doc/zerolab"
install -m 755 "$TARGET/zerolab" "$STAGE/usr/bin/zerolab"
# No unit in the package: the store only takes system services. The app writes the user unit itself the first time the
# user switches to the external screen (see zerolab-app/src/ext.rs), and the service leaves by itself when idle.
install -m 644 "$ROOT/packaging/icon.png" "$STAGE/usr/share/APPLaunch/share/images/zerolab.png"
cat > "$STAGE/usr/share/APPLaunch/applications/zerolab.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=ZeroLab
Comment=Homelab dashboard
Exec=/usr/bin/zerolab
Icon=share/images/zerolab.png
Terminal=false
Categories=Utility;
StartupNotify=false
X-Gh0st-Permissions=network
DESKTOP
chmod 644 "$STAGE/usr/share/APPLaunch/applications/zerolab.desktop"
install -m 644 "$ROOT/README.md" "$STAGE/usr/share/doc/zerolab/README.md"
install -m 644 "$ROOT/THIRD_PARTY.md" "$STAGE/usr/share/doc/zerolab/THIRD_PARTY.md"
install -m 644 "$ROOT/LICENSE" "$STAGE/usr/share/doc/zerolab/copyright"

SIZE=$(du -sk --exclude=DEBIAN "$STAGE" | cut -f1)
cat > "$STAGE/DEBIAN/control" <<CONTROL
Package: zerolab
Version: ${VERSION}-${REVISION}
Architecture: arm64
Maintainer: sukoshi1507 <17269210+sukoshi1507@users.noreply.github.com>
Installed-Size: ${SIZE}
Section: utils
Priority: optional
Depends: fonts-noto-cjk, curl, openssl
Description: Homelab dashboard for the CardputerZero
 Tiles for Pi-hole, Docker, Proxmox, Home Assistant, TrueNAS, Speedtest Tracker,
 TLS certificates and more. Statically linked Rust build. Work in progress.
CONTROL
mkdir -p "$ROOT/dist"
dpkg-deb --root-owner-group --build "$STAGE" "$OUT"
echo "== done: $OUT"
