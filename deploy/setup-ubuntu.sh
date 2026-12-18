#!/usr/bin/env bash
set -euo pipefail

# Prepares an Ubuntu machine for celltrunk: installs BlueZ, PipeWire and WirePlumber,
# installs oFono when PipeWire is older than 1.4, puts the PipeWire and WirePlumber
# configs in the paired user's ~/.config, and checks that baresip has pipewire.so.
#
# Run it with sudo as the user the phone will be paired with.

if [[ $EUID -ne 0 ]]; then
  echo "Please run as root (sudo $0)" >&2
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TARGET_USER="${SUDO_USER:-$USER}"

echo "==> Updating apt packages and installing BlueZ, PipeWire, WirePlumber, and tools..."
apt-get update
apt-get install -y --no-install-recommends \
  bluez \
  bluez-tools \
  rfkill \
  baresip \
  baresip-core \
  pipewire \
  pipewire-pulse \
  wireplumber \
  libspa-0.2-bluetooth \
  dbus-user-session

echo "==> Unblocking Bluetooth RF-kill and enabling bluetooth.service..."
rfkill unblock bluetooth || true
systemctl enable --now bluetooth

echo "==> Checking PipeWire version..."
PW_VER="$(pipewire --version 2>/dev/null | awk '/Compiled with libpipewire/ {print $NF}' || true)"
if [[ -z "$PW_VER" ]]; then
  PW_VER="$(dpkg-query -W -f='${Version}\n' pipewire 2>/dev/null || echo '0.0.0')"
fi
echo "Detected PipeWire version: $PW_VER"

PW_MAJOR=$(echo "$PW_VER" | cut -d. -f1 | tr -dc '0-9')
PW_MINOR=$(echo "$PW_VER" | cut -d. -f2 | tr -dc '0-9')
PW_MAJOR=${PW_MAJOR:-0}
PW_MINOR=${PW_MINOR:-0}

if (( PW_MAJOR < 1 || (PW_MAJOR == 1 && PW_MINOR < 4) )); then
  echo ""
  echo "NOTE: PipeWire < 1.4 detected ($PW_VER)."
  echo "Ubuntu 24.04 LTS ships PipeWire 1.0.x, which lacks org.pipewire.Telephony."
  echo "Installing oFono fallback (and set [cellular] backend = \"ofono\" in config.toml)..."
  apt-get install -y --no-install-recommends ofono || true
  systemctl enable --now ofono || true
else
  echo "PipeWire >= 1.4 detected: native org.pipewire.Telephony HFP backend is supported."
fi

echo "==> Checking whether installed baresip includes pipewire.so..."
HAVE_PW_MOD=0
for moddir in /usr/local/lib/baresip/modules /usr/lib/x86_64-linux-gnu/baresip/modules /usr/lib/aarch64-linux-gnu/baresip/modules /usr/lib/baresip/modules; do
  if [[ -f "$moddir/pipewire.so" ]]; then
    HAVE_PW_MOD=1
    echo "Found pipewire.so in $moddir"
    break
  fi
done
if (( HAVE_PW_MOD == 0 )); then
  echo ""
  echo "WARNING: Installed baresip does NOT include pipewire.so (Ubuntu apt ships v1.1.0 without it)."
  echo "For PipeWire HFP audio on Ubuntu Server, build libre v4.14.0 + baresip v4.14.0 from source:"
  echo "  apt-get install -y build-essential cmake git pkg-config libssl-dev zlib1g-dev libpipewire-0.3-dev"
  echo "  git clone --branch v4.14.0 --depth 1 https://github.com/baresip/re.git /usr/local/src/re"
  echo "  cmake -B /usr/local/src/re/build /usr/local/src/re && cmake --build /usr/local/src/re/build -j && cmake --install /usr/local/src/re/build"
  echo "  git clone --branch v4.14.0 --depth 1 https://github.com/baresip/baresip.git /usr/local/src/baresip"
  echo "  cmake -B /usr/local/src/baresip/build /usr/local/src/baresip -DMODULES='account;menu;ctrl_tcp;g711;uuid;pipewire;auresamp;ausine;aufile'"
  echo "  cmake --build /usr/local/src/baresip/build -j && cmake --install /usr/local/src/baresip/build && ldconfig"
  echo ""
fi

if [[ -n "$TARGET_USER" && "$TARGET_USER" != "root" ]]; then
  TARGET_HOME="$(getent passwd "$TARGET_USER" | cut -d: -f6)"
  echo "==> Enabling systemd lingering for $TARGET_USER so PipeWire/WirePlumber run headless..."
  loginctl enable-linger "$TARGET_USER"

  echo "==> Installing headless PipeWire loopback & WirePlumber HFP configs for $TARGET_USER..."
  install -d -o "$TARGET_USER" -g "$TARGET_USER" -m 0755 \
    "$TARGET_HOME/.config/pipewire/pipewire.conf.d" \
    "$TARGET_HOME/.config/wireplumber/wireplumber.conf.d"
  install -o "$TARGET_USER" -g "$TARGET_USER" -m 0644 \
    "$SCRIPT_DIR/51-celltrunk-sinks.conf" \
    "$TARGET_HOME/.config/pipewire/pipewire.conf.d/51-celltrunk-sinks.conf"
  install -o "$TARGET_USER" -g "$TARGET_USER" -m 0644 \
    "$SCRIPT_DIR/51-celltrunk-hfp.conf" \
    "$TARGET_HOME/.config/wireplumber/wireplumber.conf.d/51-celltrunk-hfp.conf"
  echo "Restart $TARGET_USER's PipeWire/WirePlumber session when logged in as $TARGET_USER:"
  echo "  systemctl --user restart pipewire pipewire-pulse wireplumber"
fi

echo ""
echo "Done. Next: pair the phone and install celltrunk, as docs/linux.md describes."
