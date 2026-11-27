#!/usr/bin/env bash
# Build the Ubuntu 24.04 / Zorin OS 18 .deb (ADR-015).
#
# The package contains exactly what a user runs: the daemon, the CLI, the GUI
# (when built) and the systemd user unit. Dependencies are computed by
# dpkg-shlibdeps, so the list is the binary's real DT_NEEDED set rather than a
# guess maintained by hand.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)"
if command -v dpkg >/dev/null 2>&1; then
  arch="$(dpkg --print-architecture)"
else
  # Running on a non-Debian host (e.g. Arch) to cross-check the recipe; the
  # package is still a Debian package, so map uname to Debian's arch names.
  arch="$(uname -m | sed -e 's/^x86_64$/amd64/' -e 's/^aarch64$/arm64/')"
fi
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

cd "$root"
bin_dir="${OWLD_BIN_DIR:-target/release}"
if [ -z "${OWLD_BIN_DIR:-}" ]; then
  cargo build --release --locked
fi

install -Dm755 "$bin_dir/owld" "$stage/usr/bin/owld"
install -Dm755 "$bin_dir/owlctl" "$stage/usr/bin/owlctl"
install -Dm644 packaging/systemd/owld.service "$stage/usr/lib/systemd/user/owld.service"
install -Dm644 README.md "$stage/usr/share/doc/owld/README.md"
install -Dm644 LICENSE "$stage/usr/share/doc/owld/copyright" 2>/dev/null || true

size="$(du -sk "$stage" | cut -f1)"
depends="libc6"
if command -v dpkg-shlibdeps >/dev/null 2>&1; then
  shlibs="$(dpkg-shlibdeps -O "$stage/usr/bin/owld" "$stage/usr/bin/owlctl" 2>/dev/null || true)"
  parsed="${shlibs#*shlibs:Depends=}"
  if [ -n "$parsed" ] && [ "$parsed" != "$shlibs" ]; then
    depends="$parsed"
  fi
else
  echo "build-deb: dpkg-shlibdeps not found; falling back to Depends: libc6" >&2
fi
mkdir -p "$stage/DEBIAN"
cat > "$stage/DEBIAN/control" <<CONTROL
Package: owld
Version: $version
Section: x11
Priority: optional
Architecture: $arch
Maintainer: OWLD contributors <owld@example.invalid>
Installed-Size: $size
Depends: $depends
Recommends: gstreamer1.0-tools, gstreamer1.0-plugins-good, gstreamer1.0-plugins-bad, libwayland-client0, libvulkan1
Description: low-resource live wallpaper engine for Wayland
 OWLD presents static images, animated images and video as Wayland layer-shell
 wallpapers on Hyprland and Caelestia, with GPU transitions and a resource
 governor. The GUI is optional; the daemon and owlctl are the product.
CONTROL

if ! command -v dpkg-deb >/dev/null 2>&1; then
  echo "build-deb: dpkg-deb is required (install dpkg); staged tree left at $stage" >&2
  trap - EXIT
  exit 1
fi

dpkg-deb --root-owner-group --build "$stage" "target/owld_${version}_${arch}.deb"
echo "built target/owld_${version}_${arch}.deb"
