#!/usr/bin/env bash
set -euo pipefail

# Prepares an Ubuntu machine for celltrunk: installs BlueZ, PipeWire and WirePlumber,
# installs oFono when PipeWire is older than 1.4, puts the PipeWire and WirePlumber
# configs in the paired user's ~/.config. baresip is not installed: the Docker
# image has its own, and docs/linux.md shows how to build it otherwise.
#
# Run it with sudo as the user the phone will be paired with.

if [[ $EUID -ne 0 ]]; then
  echo "Please run as root (sudo $0)" >&2
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TARGET_USER="${SUDO_USER:-$USER}"

echo "==> Installing BlueZ, PipeWire and WirePlumber..."
apt-get update
apt-get install -y --no-install-recommends \
  bluez \
  bluez-tools \
  rfkill \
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
