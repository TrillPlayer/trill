#!/bin/sh
# Build the amd64 .deb packages for the Trill player and the Trill relay.
#   packaging/build-debs.sh            -> packaging/out/*.deb
set -eu
cd "$(dirname "$0")/.."
root=$(pwd)
out="$root/packaging/out"
mkdir -p "$out"

cargo build --release --locked --offline --manifest-path slimproto-player/Cargo.toml
cargo build --release --locked --offline --manifest-path relay/Cargo.toml

# The newest glibc symbol each binary needs, for the Depends line.
glibc() { objdump -T "$1" | grep -o 'GLIBC_[0-9.]*' | sort -V | tail -1 | cut -d_ -f2; }

build() { # name version dir
  find "$3" -type d -exec chmod 755 {} +
  dpkg-deb --root-owner-group --build "$3" "$out/$1_$2_amd64.deb" >/dev/null
  echo "$out/$1_$2_amd64.deb"
}

# ---------------------------------------------------------------- trill-player
v=$(sed -n 's/^version = "\(.*\)"/\1/p' slimproto-player/Cargo.toml | head -1)
d=$(mktemp -d)
install -Dm755 slimproto-player/target/release/slimproto-player "$d/usr/bin/trill-player"
install -Dm755 packaging/player/trill-player-service "$d/usr/lib/trill-player/trill-player-service"
install -Dm644 packaging/player/trill-player.service "$d/usr/lib/systemd/user/trill-player.service"
install -Dm644 packaging/player/player.conf "$d/usr/share/doc/trill-player/player.conf.example"
install -Dm644 packaging/player/README "$d/usr/share/doc/trill-player/README"
install -Dm644 slimproto-player/LICENSE "$d/usr/share/doc/trill-player/copyright"
install -Dm644 slimproto-player/LICENSE-APACHE "$d/usr/share/doc/trill-player/LICENSE-APACHE"
git -C slimproto-player archive --format=tar.gz HEAD > "$d/usr/share/doc/trill-player/player-source.tar.gz"
mkdir -p "$d/DEBIAN"
cat > "$d/DEBIAN/control" <<CONTROL
Package: trill-player
Version: $v
Architecture: amd64
Maintainer: Trill <trill@localhost>
Depends: libc6 (>= $(glibc "$d/usr/bin/trill-player")), libpulse0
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
v=$(sed -n 's/^version = "\(.*\)"/\1/p' relay/Cargo.toml | head -1)
d=$(mktemp -d)
install -Dm755 relay/target/release/trill-relay "$d/usr/bin/trill-relay"
install -Dm644 packaging/relay/trill-relay.service "$d/usr/lib/systemd/system/trill-relay.service"
install -Dm640 packaging/relay/servers "$d/etc/trill-relay/servers"
install -Dm644 packaging/relay/README "$d/usr/share/doc/trill-relay/README"
mkdir -p "$d/DEBIAN"
echo /etc/trill-relay/servers > "$d/DEBIAN/conffiles"
cat > "$d/DEBIAN/control" <<CONTROL
Package: trill-relay
Version: $v
Architecture: amd64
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
