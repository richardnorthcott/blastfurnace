# SPDX-FileCopyrightText: 2026 Enfour, Inc.
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# The Blastfurnace server, its command line client and the web client's
# WebAssembly, in one image. Build from the repository's root:
#   docker build -t blastfurnace .
# Run it with compose.yaml in this folder; see docs/quickstart/docker.md.

FROM rust:1-bookworm AS build
WORKDIR /src
RUN rustup target add wasm32-unknown-unknown
COPY . .
RUN cargo build --release --locked -p blastfurnace-server -p blastfurnace-cli \
 && scripts/build-web.sh --locked

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl libssl3 \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --home /data --uid 10001 furnace \
 && mkdir -p /data && chown furnace /data && chmod 700 /data
COPY --from=build /src/target/release/blastfurnace-server /src/target/release/blastfurnace /usr/local/bin/
# The server looks for the web client in ../share/blastfurnace/web next to itself.
COPY --from=build /src/web/blastfurnace.wasm /usr/local/share/blastfurnace/web/blastfurnace.wasm
USER furnace
ENV BLASTFURNACE_DATA=/data
VOLUME ["/data"]
EXPOSE 8640
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
  CMD curl -fsS http://127.0.0.1:8640/.well-known/blastfurnace > /dev/null || exit 1
ENTRYPOINT ["blastfurnace-server"]
# Plain HTTP on every address of the container: put a TLS proxy in front
# (or give --tls-cert/--tls-key), and set --public-url to its address.
CMD ["serve", "--listen", "0.0.0.0:8640", "--insecure-http", "--tailscale", "off", "--no-bonjour"]
