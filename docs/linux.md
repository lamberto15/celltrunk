# Running celltrunk on Linux with a phone

This is the setup that has been used so far: Ubuntu 26.04 on an x86 mini PC, its
built-in Bluetooth, and one phone. Other distributions should work if they have
PipeWire 1.4 or later; the package names will differ.

## 1. Packages and PipeWire

From a checkout of this repository, as the user the phone will be paired with:

```sh
sudo ./deploy/setup-ubuntu.sh
```

It installs BlueZ, PipeWire and WirePlumber, unblocks Bluetooth, turns on lingering
for your user (so PipeWire keeps running with nobody logged in), and copies two
config files into your `~/.config`:

- `51-celltrunk-sinks.conf` creates two mono loopbacks, `gsm_rx_*` (phone to
  baresip) and `gsm_tx_*` (baresip to phone). With fixed node names, the audio is
  wired the same way on every call whatever phone is connected.
- `51-celltrunk-hfp.conf` turns off WirePlumber's seat monitoring (without that,
  Bluetooth audio stops on a server with no one at the console), selects the native
  HFP backend, and routes the phone and baresip to those loopbacks.

Then restart your session's audio:

```sh
systemctl --user restart pipewire pipewire-pulse wireplumber
```

If PipeWire is older than 1.4 (Ubuntu 24.04 ships 1.0), the script installs oFono
instead and you set `backend = "ofono"`. That backend has not been tested with a
phone yet.

## 2. Pair the phone

```sh
bluetoothctl
  power on
  agent on
  default-agent
  scan on          # wait for the phone to appear
  pair XX:XX:XX:XX:XX:XX
  trust XX:XX:XX:XX:XX:XX
  connect XX:XX:XX:XX:XX:XX
```

On Android, open the Bluetooth details of the server and make sure "Phone calls" is
on. An iPhone needs nothing more.

Check that PipeWire sees the phone as an audio gateway:

```sh
busctl --user call org.pipewire.Telephony /org/pipewire/Telephony \
  org.freedesktop.DBus.ObjectManager GetManagedObjects
```

You should see an object like `/org/pipewire/Telephony/ag1` whose `Address` is the
phone's. `wpctl status` should list the phone under Devices and the four `gsm_`
nodes under Filters.

**Pair one phone at a time.** With two phones connected to one adapter, both send
their call audio to the same loopbacks. Disconnect the one you are not using
(`bluetoothctl disconnect ...`), or give each its own USB Bluetooth adapter.

## 3. Run celltrunk in Docker

The image, `ghcr.io/lamberto15/celltrunk`, holds celltrunk and baresip 4.14 with
its PipeWire module, for amd64 and arm64. Bluetooth and PipeWire stay on the host;
the container reaches them through your user's `/run/user/<uid>` directory and
runs as you.

```sh
git clone https://github.com/lamberto15/celltrunk.git && cd celltrunk
cp config.example.toml config.toml
chmod 600 config.toml
```

In `config.toml`, besides the server address and credentials:

```toml
[sip]
local_bind_ip = "192.168.1.50"      # this machine's address facing the server
baresip_runtime_dir = "/var/lib/celltrunk/baresip"

[audio]
mode = "pipewire"
source = "pipewire,gsm_rx_src"
player = "pipewire,gsm_tx_sink"

[cellular]
backend = "pipewire"
bluetooth_address = "XX:XX:XX:XX:XX:XX"
```

`compose.yaml` assumes your UID is 1000 (`id -u` says). If it is not, change the
three 1000s in it. Then:

```sh
docker compose up -d
docker compose logs -f
```

The container uses the host's network, so SIP and RTP leave from the host's own
address. If Kamailio and FreeSWITCH run on this same machine, start it with the
second compose file instead, which gives celltrunk an address of its own (see
[same-host.md](same-host.md)):

```sh
docker compose -f compose.yaml -f compose.same-host.yaml up -d
```

On start you should see the phone found (`/org/pipewire/Telephony/ag1`), baresip
connected to PipeWire, and a `Registered` line for your trunk.

Tags: `latest` is the newest release, `main` the newest commit, and each release
also has its version (`0.1.0`). The Docker image has been built and started, but not
yet used for a real call. The
install below, without Docker, is the one calls have been made through.

## 3b. Or run it without Docker

Ubuntu's baresip package is old (1.1.0) and has no PipeWire module, so build libre
and baresip from source, then celltrunk:

```sh
sudo apt-get install -y build-essential cmake git pkg-config libssl-dev zlib1g-dev libpipewire-0.3-dev

git clone --branch v4.14.0 --depth 1 https://github.com/baresip/re.git
cmake -B re/build re -DCMAKE_BUILD_TYPE=Release
cmake --build re/build -j"$(nproc)" && sudo cmake --install re/build

git clone --branch v4.14.0 --depth 1 https://github.com/baresip/baresip.git
cmake -B baresip/build baresip -DCMAKE_BUILD_TYPE=Release \
  -DMODULES="account;menu;ctrl_tcp;g711;uuid;pipewire;auresamp;ausine;aufile"
cmake --build baresip/build -j"$(nproc)" && sudo cmake --install baresip/build
sudo ldconfig

cargo build --release
sudo install -m 0755 target/release/celltrunk /usr/local/bin/
sudo install -d -o $USER -g $USER /etc/celltrunk /var/lib/celltrunk/baresip
cp config.example.toml /etc/celltrunk/config.toml
chmod 600 /etc/celltrunk/config.toml
```

Edit `/etc/celltrunk/config.toml` as in the Docker section, check it with
`celltrunk check-config --config /etc/celltrunk/config.toml`, and install the
service:

```sh
sudo cp deploy/celltrunk.service /etc/systemd/system/
sudo systemctl edit --full celltrunk   # set User=, Group= and the UID in the /run/user paths
sudo systemctl enable --now celltrunk
journalctl -u celltrunk -f
```

## When something is wrong

**Is audio flowing?** During a call:

```sh
pw-link -l | grep -E 'gsm_|bluez|baresip'
```

You should see the phone's input go to `gsm_rx_sink`, `gsm_rx_src` to baresip, and
baresip to `gsm_tx_sink`, `gsm_tx_src` to the phone's output. To see RTP, watch the
SIP-facing interface with `tcpdump -nn udp and not port 5060`: there should be a
packet every 20 ms in each direction.

| What you see | Why | What to do |
|---|---|---|
| Silence while the number rings, before anyone answers | baresip was answering early media `recvonly` | celltrunk sets `answermode=early`; if you write baresip's config by hand, do the same |
| A decline recorded as no answer, or an unanswered call as busy | HFP gives no cause, so celltrunk goes by ring time: under 25 s is busy, longer is no answer | Expected when someone declines after a long ring, or the network stops ringing early. See [internals.md](internals.md) |
| Every outbound call fails at once with `no laddr` | `net_interface` excludes the interface facing the server | Set `net_interface = ""` |
| No phone found, or no Bluetooth audio, after a reboot | Bluetooth is rfkill-blocked, or WirePlumber stopped Bluetooth with no one logged in | `rfkill unblock bluetooth`, `loginctl enable-linger $USER`, and check that `51-celltrunk-hfp.conf` is installed |
| Choppy audio or none, with two phones paired | Both phones' audio is mixed into the same loopbacks | Keep one phone connected per adapter |
| Hangup or audio problems on the server's own machine | celltrunk shares the server's IP | See [same-host.md](same-host.md) |

After a reboot of the phone or the server, reconnect with
`bluetoothctl connect XX:XX:XX:XX:XX:XX`. A trusted phone usually reconnects by itself.
