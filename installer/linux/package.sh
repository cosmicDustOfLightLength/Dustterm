#!/usr/bin/env bash
# Makes the packages for Debian / Ubuntu (.deb) and Fedora / openSUSE (.rpm) in `dist`.
# Run after: cargo build --release --locked -p dustterm-desktop
# Needs dpkg-dev, rpm and cargo-about (see installer/package.ps1).
# The packages work on systems with the same or a newer glibc than the one here.
set -euo pipefail
umask 022

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
work="$root/target/package-linux"
files="$work/files"
version=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\([0-9.]*\)"$/\1/p' "$root/Cargo.toml")
[ -n "$version" ] || { echo "No version in Cargo.toml" >&2; exit 1; }

rm -rf "$work"
mkdir -p "$files" "$root/dist"

docs="$files/usr/share/doc/dustterm"
icons="$files/usr/share/icons/hicolor"
install -Dm755 "$root/target/release/dustterm" "$files/usr/bin/dustterm"
install -Dm644 "$here/dustterm.desktop" "$files/usr/share/applications/dustterm.desktop"
install -Dm644 "$root/resources/icons/32x32.png" "$icons/32x32/apps/dustterm.png"
install -Dm644 "$root/resources/icons/128x128.png" "$icons/128x128/apps/dustterm.png"
install -Dm644 "$root/resources/icons/128x128@2x.png" "$icons/256x256/apps/dustterm.png"
install -Dm644 "$root/resources/icons/dustterm.svg" "$icons/scalable/apps/dustterm.svg"
install -Dm644 "$root/LICENSE" "$docs/copyright"
install -m644 "$root/README.md" "$root/THIRD_PARTY_NOTICES.md" "$docs/"
(cd "$root" && cargo about generate --locked --workspace \
  --output-file "$docs/THIRD_PARTY_LICENSES.html" licenses/third-party-dependencies.hbs)
chmod 644 "$docs/THIRD_PARTY_LICENSES.html"

rpmbuild -bb --quiet --target x86_64 \
  --define "_topdir $work/rpm" \
  --define "program_version $version" \
  --define "files_root $files" \
  "$here/dustterm.spec"
cp "$work/rpm/RPMS/x86_64/dustterm-$version-1.x86_64.rpm" "$root/dist/Dustterm-$version-x64.rpm"

# dpkg-shlibdeps finds the packages of the linked libraries. The others are opened while the
# program runs.
mkdir -p "$work/deb/debian"
printf 'Source: dustterm\n\nPackage: dustterm\nArchitecture: amd64\n' > "$work/deb/debian/control"
linked=$(cd "$work/deb" && dpkg-shlibdeps -O "$files/usr/bin/dustterm" | sed 's/^shlibs:Depends=//')
[ -n "$linked" ] || { echo "No dependencies were found" >&2; exit 1; }
size=$(du -sk "$files" | cut -f1)
mkdir "$files/DEBIAN"
cat > "$files/DEBIAN/control" <<END
Package: dustterm
Version: $version
Architecture: amd64
Maintainer: cosmicDustOfLightLength <cosmicDustOfLightLength@users.noreply.github.com>
Installed-Size: $size
Depends: $linked, libegl1, libvulkan1, libwayland-client0, libwayland-egl1
Recommends: mesa-vulkan-drivers
Section: net
Priority: optional
Homepage: https://github.com/cosmicDustOfLightLength/Dustterm
Description: SSH and serial terminal
 Dustterm is a terminal for SSH, serial ports, containers and Android phones,
 with SFTP, port forwarding and an encrypted store for passwords.
END
dpkg-deb --root-owner-group -Zxz --build "$files" "$root/dist/Dustterm-$version-x64.deb"
