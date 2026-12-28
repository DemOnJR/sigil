#!/bin/sh
# Make the Debian package from a built program:
#   packaging/linux/build-deb.sh <program> <build: shortsha-yyyymmddHHMM> <output.deb>
# It is called sigil-poe2: Debian's own `sigil` is an editor for e-books.
set -eu
program=$1 build=$2 output=$3
here=$(cd "$(dirname "$0")" && pwd)
version=$(sed -n 's/^version = "\(.*\)"\r\{0,1\}$/\1/p' "$here/../../Cargo.toml" | head -1)
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
chmod 755 "$root"

install -Dm755 "$program" "$root/usr/bin/sigil-poe2"
install -Dm644 "$here/sigil-poe2.png" "$root/usr/share/icons/hicolor/256x256/apps/sigil-poe2.png"
install -Dm644 "$here/sigil-poe2.desktop" "$root/usr/share/applications/sigil-poe2.desktop"
install -Dm644 "$here/sigil-poe2-autostart.desktop" "$root/etc/xdg/autostart/sigil-poe2.desktop"
install -Dm644 "$here/../../LICENSE" "$root/usr/share/doc/sigil-poe2/copyright"
mkdir -p "$root/DEBIAN"
echo /etc/xdg/autostart/sigil-poe2.desktop > "$root/DEBIAN/conffiles"
install -m755 "$here/prerm" "$root/DEBIAN/prerm"
cat > "$root/DEBIAN/control" <<EOF
Package: sigil-poe2
Version: $version+${build##*-}.${build%-*}
Architecture: amd64
Maintainer: DemOnJR <DemOnJR@users.noreply.github.com>
Installed-Size: $(du -sk --exclude=DEBIAN "$root" | cut -f1)
Depends: libc6 (>= 2.35), libgcc-s1, libxcb1, libxcb-xkb1, libxkbcommon0, libxkbcommon-x11-0, tesseract-ocr
Recommends: mesa-vulkan-drivers | vulkan-driver, libglib2.0-bin
Suggests: gnome-shell-extension-appindicator
Section: games
Priority: optional
Homepage: https://poe2.pbcv.dev
Description: price check overlay for Path of Exile 2
 Sigil shows prices over Path of Exile 2 running under Steam's Proton: a price
 check on Alt+E, and prices on the items in the inventory and stash. It starts
 with the system, sits in the tray and updates itself.
 .
 Not affiliated with or endorsed by Grinding Gear Games.
EOF
dpkg-deb --root-owner-group -Zxz --build "$root" "$output"
