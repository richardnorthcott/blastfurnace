# SPDX-FileCopyrightText: 2026 Enfour, Inc.
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# A Blastfurnace server to run as a Flux node beside a Buzz relay.
# Build from the repository's root:
#   docker build -f packaging/flux-node/Dockerfile -t blastfurnace-flux-node .
# See compose.yaml in this folder and "Running a Flux node" in docs/RUNNING.md.

FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p blastfurnace-server

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --home /data --uid 10001 furnace \
 && mkdir -p /data && chown furnace /data
COPY --from=build /src/target/release/blastfurnace-server /usr/local/bin/blastfurnace-server
USER furnace
ENV BLASTFURNACE_DATA=/data
VOLUME ["/data"]
EXPOSE 8640
ENTRYPOINT ["blastfurnace-server"]
# Plain HTTP on every address of the container: put TLS in front.
CMD ["serve", "--listen", "0.0.0.0:8640", "--insecure-http", "--tailscale", "off", "--no-bonjour"]
