#!/bin/sh
# Creates the `celltrunk` network namespace and a veth pair:
#   host side veth-ct-host 10.200.0.1/30, namespace side veth-ct-ns 10.200.0.2/30.
# Safe to run again: the old pair is removed first.
set -eu
ip netns list | grep -qw celltrunk || ip netns add celltrunk
ip link del veth-ct-host 2>/dev/null || true
ip link add veth-ct-host type veth peer name veth-ct-ns
ip link set veth-ct-ns netns celltrunk
ip addr add 10.200.0.1/30 dev veth-ct-host
ip link set veth-ct-host up
ip -n celltrunk link set lo up
ip -n celltrunk addr add 10.200.0.2/30 dev veth-ct-ns
ip -n celltrunk link set veth-ct-ns up
ip -n celltrunk route replace default via 10.200.0.1 dev veth-ct-ns
