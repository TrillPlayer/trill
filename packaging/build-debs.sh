#!/bin/sh
# Build native Trill debs and relocatable tarballs on Linux amd64 or arm64.
#   packaging/build-debs.sh            -> packaging/out/*.deb
set -eu
cd "$(dirname "$0")/.."
root=$(pwd)
out=${TRILL_OUT:-"$root/packaging/out"}
arch=$(dpkg --print-architecture)
case "$arch" in amd64|arm64) ;; *) echo "Unsupported architecture $arch" >&2; exit 1;; esac
v=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
test -n "$v"
export TRILL_BUILD_KEYS=/dev/null
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2}

mkdir -p "$out"

cargo build --release --locked --offline
cargo build --release --locked --offline --manifest-path slimproto-player/Cargo.toml --features alsa
cargo build --release --locked --offline --manifest-path relay/Cargo.toml

# The newest glibc symbol each binary needs, for the Depends line.
glibc() { objdump -T "$1" | grep -o 'GLIBC_[0-9.]*' | sort -V | tail -1 | cut -d_ -f2; }

build() { # name version dir
  doc="$3/usr/share/doc/$1"
  strip --strip-unneeded "$3/usr/bin/$1"
  mkdir -p "$doc"
  case "$1" in
    trill) manifest=Cargo.toml ;;
    trill-relay) manifest=relay/Cargo.toml ;;
    trill-player) manifest=slimproto-player/Cargo.toml ;;
  esac
  python3 packaging/licenses/rust.py "$manifest" "$doc/licenses" --filter-platform "$(rustc -vV | sed -n 's/^host: //p')"
  find "$3" -type d -exec chmod 755 {} +
  dpkg-deb --root-owner-group --build "$3" "$out/${1}_${2}_${arch}.deb" >/dev/null
  echo "$out/${1}_${2}_${arch}.deb"
}

# The server is installed without starting a service or choosing a library.
d=$(mktemp -d)
install -Dm755 target/release/trill "$d/usr/bin/trill"
doc="$d/usr/share/doc/trill"
install -Dm644 packaging/licenses/GPL-3.0 "$doc/copyright"
install -Dm644 branding/fonts/OFL.txt "$doc/OFL.txt"
install -Dm644 contrib/trill.toml "$doc/trill.toml.example"
mkdir -p "$d/DEBIAN"
cat > "$d/DEBIAN/control" <<CONTROL
Package: trill
Version: $v
Architecture: $arch
Maintainer: Trill <trill@localhost>
Depends: libc6 (>= $(glibc "$d/usr/bin/trill")), libgcc-s1, ca-certificates
Recommends: ffmpeg, bubblewrap, util-linux
Section: sound
Priority: optional
Homepage: https://github.com/TrillPlayer/trill
Description: Trill music and audiobook server
 Serve a local library to browsers and network players.
CONTROL
build trill "$v" "$d"
rm -rf "$d"

# ---------------------------------------------------------------- trill-player
d=$(mktemp -d)
install -Dm755 slimproto-player/target/release/slimproto-player "$d/usr/bin/trill-player"
install -Dm755 packaging/player/trill-player-service "$d/usr/lib/trill-player/trill-player-service"
install -Dm644 packaging/player/trill-player.service "$d/usr/lib/systemd/user/trill-player.service"
install -Dm644 packaging/player/player.conf "$d/usr/share/doc/trill-player/player.conf.example"
install -Dm644 packaging/player/README "$d/usr/share/doc/trill-player/README"
install -Dm644 slimproto-player/LICENSE "$d/usr/share/doc/trill-player/copyright"
install -Dm644 slimproto-player/LICENSE-APACHE "$d/usr/share/doc/trill-player/LICENSE-APACHE"
if [ -e slimproto-player/.git ]; then
  git -C slimproto-player archive --format=tar.gz HEAD > "$d/usr/share/doc/trill-player/player-source.tar.gz"
else
  tar -czf "$d/usr/share/doc/trill-player/player-source.tar.gz" -C slimproto-player src Cargo.toml Cargo.lock LICENSE LICENSE-APACHE
fi
mkdir -p "$d/DEBIAN"
cat > "$d/DEBIAN/control" <<CONTROL
Package: trill-player
Version: $v
Architecture: $arch
Maintainer: Trill <trill@localhost>
Depends: libc6 (>= $(glibc "$d/usr/bin/trill-player")), libpulse0, libasound2
Recommends: pipewire-pulse | pulseaudio
Section: sound
Priority: optional
Homepage: https://github.com/TrillPlayer/trill
Description: Trill player for the desktop
 Plays music from a Trill server through your desktop's sound (PipeWire or
 PulseAudio). It runs as you, as a user service you switch on yourself:
   systemctl --user enable --now trill-player
CONTROL
build trill-player "$v" "$d"
rm -rf "$d"

# ---------------------------------------------------------------- trill-relay
d=$(mktemp -d)
install -Dm755 relay/target/release/trill-relay "$d/usr/bin/trill-relay"
install -Dm644 packaging/relay/trill-relay.service "$d/usr/lib/systemd/system/trill-relay.service"
install -Dm640 packaging/relay/servers "$d/etc/trill-relay/servers"
install -Dm644 packaging/licenses/Apache-2.0 "$d/usr/share/doc/trill-relay/copyright"
install -Dm644 packaging/relay/README "$d/usr/share/doc/trill-relay/README"
mkdir -p "$d/DEBIAN"
echo /etc/trill-relay/servers > "$d/DEBIAN/conffiles"
cat > "$d/DEBIAN/control" <<CONTROL
Package: trill-relay
Version: $v
Architecture: $arch
Maintainer: Trill <trill@localhost>
Depends: libc6 (>= $(glibc "$d/usr/bin/trill-relay")), adduser
Section: net
Priority: optional
Homepage: https://github.com/TrillPlayer/trill
Description: Relay for reaching a Trill server from away from home
 Runs on a machine with a public address (a small VPS) and forwards Trill
 apps' encrypted connections to a home Trill server that keeps a connection
 open to it, so the server needs no open ports or public address.
CONTROL
cat > "$d/DEBIAN/postinst" <<'POSTINST'
#!/bin/sh
set -e
if [ "$1" = configure ]; then
  getent passwd trill-relay >/dev/null || adduser --system --group --no-create-home --home /nonexistent --quiet trill-relay
  chown root:trill-relay /etc/trill-relay/servers
  chmod 640 /etc/trill-relay/servers
fi
if [ "$1" = configure ] && [ -d /run/systemd/system ]; then
  systemctl daemon-reload || true
  systemctl enable trill-relay.service >/dev/null 2>&1 || true
  systemctl restart trill-relay.service || true
fi
POSTINST
cat > "$d/DEBIAN/prerm" <<'PRERM'
#!/bin/sh
set -e
if [ "$1" = remove ] && [ -d /run/systemd/system ]; then
  systemctl disable --now trill-relay.service >/dev/null 2>&1 || true
fi
PRERM
chmod 755 "$d/DEBIAN/postinst" "$d/DEBIAN/prerm"
build trill-relay "$v" "$d"
rm -rf "$d"

packaging/linux-bundle.sh "$arch"
