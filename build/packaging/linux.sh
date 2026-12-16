#!/bin/bash
set -euo pipefail
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out="Nova-$version-x86_64.AppImage"
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
app="$tmp/Nova"
install -Dm755 "${1:-target/release/nova}" "$app/usr/bin/nova"
install -Dm644 nova.png "$app/usr/share/icons/hicolor/256x256/apps/nova.png"
install -Dm644 nova.desktop "$app/usr/share/applications/nova.desktop"
mkdir -p "$app/usr/share/doc/nova"
cp -r Dependencies.txt notices packaging/LICENSE-runtime "$app/usr/share/doc/nova/"
cp nova.desktop nova.png packaging/AppRun "$app/"
chmod +x "$app/AppRun"
ln -s nova.png "$app/.DirIcon"
tar -C "$tmp" -cJf "Nova-$version-linux-x86_64.tar.xz" Nova
runtime=${RUNTIME:-$tmp/runtime}
if [[ ! -f "$runtime" ]]; then
 curl -fLsS -H 'Accept: application/octet-stream' https://api.github.com/repos/AppImage/type2-runtime/releases/assets/657374641 -o "$runtime"
fi
echo "617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46  $runtime" | sha256sum -c -
cp "$runtime" "$out"
mksquashfs "$app" "$out" -offset "$(stat -c %s "$runtime")" -comp zstd -Xcompression-level 18 -all-root -noappend -no-progress -processors 3 >/dev/null
dd if="$runtime" of="$out" conv=notrunc status=none
chmod +x "$out"
