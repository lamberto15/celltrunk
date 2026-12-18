# syntax=docker/dockerfile:1
#
# celltrunk together with baresip and its PipeWire module, which Ubuntu's own
# baresip package lacks. Bluetooth, PipeWire and the pairing stay on the host;
# the container uses them through the user's sockets in /run/user/<uid>.
# See docs/linux.md.

ARG UBUNTU=ubuntu:26.04

FROM ${UBUNTU} AS baresip
ARG BARESIP_VERSION=v4.14.0
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      build-essential cmake git pkg-config ca-certificates \
      libssl-dev zlib1g-dev libpipewire-0.3-dev \
 && rm -rf /var/lib/apt/lists/*
RUN git clone --branch ${BARESIP_VERSION} --depth 1 https://github.com/baresip/re.git /src/re \
 && cmake -B /src/re/build /src/re -DCMAKE_BUILD_TYPE=Release \
 && cmake --build /src/re/build -j"$(nproc)" \
 && cmake --install /src/re/build
RUN git clone --branch ${BARESIP_VERSION} --depth 1 https://github.com/baresip/baresip.git /src/baresip \
 && cmake -B /src/baresip/build /src/baresip -DCMAKE_BUILD_TYPE=Release \
      -DMODULES="account;menu;ctrl_tcp;g711;uuid;pipewire;auresamp;ausine;aufile" \
 && cmake --build /src/baresip/build -j"$(nproc)" \
 && cmake --install /src/baresip/build

FROM rust:1-trixie AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p celltrunk \
 && cp target/release/celltrunk /usr/local/bin/celltrunk

FROM ${UBUNTU}
RUN apt-get update \
 && apt-get install -y --no-install-recommends libpipewire-0.3-0t64 libssl3t64 zlib1g ca-certificates \
 && rm -rf /var/lib/apt/lists/*
COPY --from=baresip /usr/local /usr/local
COPY --from=build /usr/local/bin/celltrunk /usr/local/bin/celltrunk
# The container runs as the host user that owns PipeWire, whose UID varies,
# so baresip's runtime directory is writable by anyone, like /tmp.
RUN ldconfig && mkdir -m 1777 /var/lib/celltrunk
ENTRYPOINT ["celltrunk"]
CMD ["run", "--config", "/etc/celltrunk/config.toml"]
