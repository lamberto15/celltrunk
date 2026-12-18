# celltrunk

celltrunk turns an ordinary mobile phone into a one-line SIP trunk. A Linux box
pairs with the phone over Bluetooth, the way a car kit does, and registers with
your SIP server as a trunk. Calls your server sends to the trunk are dialled on the
phone's SIM; calls that ring the phone are sent to your server.

It exists because a cheap GSM gateway is still a box you have to buy, while most of
us have an old phone in a drawer. One phone gives one line. It is not a
replacement for a real gateway in a call centre, but it is enough for a small
office, a lab, or for testing a dialer against a real mobile network.

```
 your SIP server  <-- SIP/RTP (UDP, G.711) -->  celltrunk + baresip  <-- Bluetooth HFP -->  phone  <-->  mobile network
```

celltrunk does not speak SIP itself. [baresip](https://github.com/baresip/baresip)
does the SIP and RTP, and celltrunk drives it over its `ctrl_tcp` socket. On the
phone side it talks to PipeWire's Bluetooth telephony API over D-Bus.

## Status

Early, and used by one person so far. What has been tried:

- Ubuntu 26.04, PipeWire 1.6.2, BlueZ 5.80+, baresip 4.14.0 built from source.
- An Android phone (Realme 8 5G) and an iPhone, one at a time.
- A Kamailio + FreeSWITCH server, with celltrunk registering as a trunk.
- Calls both ways with two-way audio, busy, no answer, hangup from either side,
  CANCEL before answer, and DTMF.

Not tried yet: the oFono backend with a real phone, any distribution other than
Ubuntu, and any SIP server other than Kamailio.

## What your SIP server needs

- To accept a trunk that registers with a username and password (digest auth), and
  to send its calls to the registered contact.
- G.711 (PCMA or PCMU) at 8 kHz, and RFC 2833 telephone-events for DTMF.
- To send one call at a time. A second INVITE while a call is up gets `486 Busy Here`.

When the phone rings, celltrunk sends an INVITE to `inbound_did` on the server, with
the caller's number as the From user.

## Try it on a Mac, without a phone

The mock backend replaces the phone with a small HTTP API, so you can see calls go
through your SIP server before you touch Bluetooth.

```sh
brew install baresip
cp config.example.toml config.local.toml   # set registrar_host and the credentials
cargo run -p celltrunk -- run --config config.local.toml
```

Then play the phone's part:

```sh
curl localhost:8088/status
curl -X POST localhost:8088/mock/inbound -H 'content-type: application/json' -d '{"caller_id":"+15550001111"}'
curl -X POST localhost:8088/mock/answer
curl -X POST localhost:8088/mock/reject -H 'content-type: application/json' -d '{"cause":"busy"}'
curl -X POST localhost:8088/mock/dtmf -H 'content-type: application/json' -d '{"digits":"12#"}'
curl -X POST localhost:8088/mock/hangup
curl -X POST localhost:8088/mock/bt-disconnect   # and bt-reconnect
```

An outbound call from your server shows up in `/status` as dialling; answer, reject
or hang it up with the calls above. `/mock/ringing` makes it alert first.

## Run it with a phone

You need a Linux machine with Bluetooth and PipeWire 1.4 or later.
[docs/linux.md](docs/linux.md) goes through it: setting up PipeWire, pairing the
phone, and running celltrunk, either from the Docker image (which brings its own
baresip) or built from source as a systemd service.

If celltrunk runs on the same machine as Kamailio and FreeSWITCH, read
[docs/same-host.md](docs/same-host.md) as well. It has to run in its own network
namespace there, or hangups and audio go wrong.

## Things to know

- **One phone per Bluetooth adapter.** Two phones on one adapter mix their audio.
  For a second line, add a USB Bluetooth dongle and a second celltrunk.
- **Hangup causes are guessed.** HFP does not say why a call ended, so celltrunk
  infers busy, no answer or failure from how far the call got and how long it took
  (see [docs/internals.md](docs/internals.md)). The guess is right for the common
  cases; an unusual network announcement can fool it.
- **No `Reason` header.** baresip's control socket sets the SIP status code but not a
  Q.850 `Reason` header, so the server sees `486`, `480`, `404` or `503` only.
- **The phone must keep its audio on Bluetooth.** If the phone switches a call to
  its own speaker, celltrunk carries silence.

## Building and testing

```sh
cargo test --workspace     # the baresip end-to-end test does nothing if baresip is not installed
cargo clippy --workspace --all-targets -- -D warnings
docker build -f deploy/Dockerfile.linux-check .   # the Linux-only backends, from a Mac
docker build -t celltrunk .                       # the image
```

The crates:

| Crate | What it holds |
|---|---|
| `gateway-core` | The backend traits, the call state machine and the engine |
| `baresip-ctrl` | The `ctrl_tcp` client, baresip's generated config, the child process |
| `cellular-linux` | The PipeWire and oFono backends (Linux only) |
| `cellular-mock` | The fake phone and its HTTP API |
| `celltrunk` | The command-line program and its configuration |

## License

MIT. See [LICENSE](LICENSE).
