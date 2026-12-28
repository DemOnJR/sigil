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

# What software centers show. The same as a catalog file too: App Center reads only those.
id=dev.pbcv.poe2.sigil
stamp=${build##*-}
time=$(date -ud "$(echo "$stamp" | sed 's/\(....\)\(..\)\(..\)\(..\)\(..\)/\1-\2-\3 \4:\5/')" +%s)
mkdir -p "$root/usr/share/metainfo" "$root/var/lib/swcatalog/yaml" "$root/DEBIAN"
sed "s/@VERSION@/$version+$stamp/; s/@TIME@/$time/" "$here/$id.metainfo.xml" > "$root/usr/share/metainfo/$id.metainfo.xml"
if command -v appstreamcli >/dev/null; then appstreamcli validate --no-net "$root/usr/share/metainfo/$id.metainfo.xml"; fi
python3 "$here/catalog.py" "$root/usr/share/metainfo/$id.metainfo.xml" > "$root/var/lib/swcatalog/yaml/sigil-poe2.yml"
chmod 644 "$root/usr/share/metainfo/$id.metainfo.xml" "$root/var/lib/swcatalog/yaml/sigil-poe2.yml"

echo /etc/xdg/autostart/sigil-poe2.desktop > "$root/DEBIAN/conffiles"
install -m755 "$here/prerm" "$root/DEBIAN/prerm"
cat > "$root/DEBIAN/control" <<EOF
Package: sigil-poe2
Version: $version+$stamp
Architecture: amd64
Maintainer: DemOnJR <DemOnJR@users.noreply.github.com>
Installed-Size: $(du -sk --exclude=DEBIAN "$root" | cut -f1)
Depends: libc6 (>= 2.35), libgcc-s1, libxcb1, libxcb-xkb1, libxkbcommon0, libxkbcommon-x11-0, tesseract-ocr
Recommends: mesa-vulkan-drivers | vulkan-driver, libglib2.0-bin
Suggests: gnome-shell-extension-appindicator
Section: games
Priority: optional
Homepage: https://poe2.pbcv.dev
Description: Sigil POE2 Overlay: price check for Path of Exile 2
 Hover an item in Path of Exile 2 and press Alt+E for its price, and see prices
 on the items in your inventory and stash. For the game under Steam's Proton.
 .
 After installing, start Sigil once from the app menu. From then on it starts
 when you sign in, sits in the tray and updates itself. To remove it, use
 Uninstall in Settings, About.
 .
 Free and open source (MIT), by DemOnJR.
 .
 Not affiliated with or endorsed by Grinding Gear Games.
EOF
dpkg-deb --root-owner-group -Zxz --build "$root" "$output"
