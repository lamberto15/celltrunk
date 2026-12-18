# On the same machine as Kamailio and FreeSWITCH

If celltrunk runs on the machine that also runs your Kamailio and FreeSWITCH, give
it an IP address of its own by running it in a network namespace. Without that,
two things break.

**Hangups from the phone side are lost.** A common Kamailio setup recognises
FreeSWITCH nodes by source IP only, ignoring the port (`ds_is_from_list()` on the
dispatcher set). celltrunk sending from the same IP looks like a FreeSWITCH node,
so its BYE is routed as a node's request and answered `404 Not here`. The callee
has hung up, but the call stays up on the server.

**Audio goes one way or nowhere.** Binding baresip's SIP socket to a second address
on the host is not enough: RTP still leaves from the host's main address, and the
SDP names that address too. If Kamailio rewrites the SDP for the trunk and
FreeSWITCH does not follow RTP to where it comes from (`disable-rtp-auto-adjust`),
the media never meets.

In its own namespace, celltrunk's SIP, RTP and SDP all use one address,
`10.200.0.2`. PipeWire and D-Bus still work from inside it, because they are Unix
sockets, and those do not belong to a network namespace.

## With Docker

`compose.same-host.yaml` puts the container on a Docker network of its own,
`10.200.0.0/24` on the bridge `br-celltrunk`, at `10.200.0.2`:

```sh
docker compose -f compose.yaml -f compose.same-host.yaml up -d --build
```

Traffic from the container to the host's own address is not masqueraded, so
Kamailio sees it come from `10.200.0.2`. If the host has a firewall, let it in:

```sh
sudo ufw allow in on br-celltrunk from 10.200.0.2 to <server-ip>
```

This has not been tried with a real call yet; the setup below has.

## Without Docker

```sh
sudo install -m 0755 deploy/celltrunk-netns-up.sh /usr/local/sbin/
sudo cp deploy/celltrunk-netns.service /etc/systemd/system/
sudo mkdir -p /etc/systemd/system/celltrunk.service.d
sudo cp deploy/celltrunk.service.d/netns.conf /etc/systemd/system/celltrunk.service.d/
sudo systemctl daemon-reload
sudo systemctl enable --now celltrunk-netns
```

This creates the namespace `celltrunk` with a veth pair: `10.200.0.1` on the host
side (`veth-ct-host`), `10.200.0.2` inside. If the host has a firewall, let the
namespace reach the server's address:

```sh
sudo ufw allow in on veth-ct-host from 10.200.0.2 to <server-ip>
sudo ip netns exec celltrunk ping -c 1 <server-ip>
```

## The config, either way

```toml
[sip]
registrar_host = "<server-ip>"   # the host's own LAN address, where Kamailio listens
local_bind_ip = "10.200.0.2"
net_interface = ""
```

Restart celltrunk. In Kamailio the trunk should now register from
`10.200.0.2:5070`.
