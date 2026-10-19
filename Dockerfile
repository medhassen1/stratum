# syntax=docker/dockerfile:1

# ---- build ---------------------------------------------------------------
FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY src ./src
# The manifest declares example and test targets that are not needed here;
# only the binary is built, so cargo does not need those directories.
RUN cargo build --release --locked --bin stratum

# ---- runtime -------------------------------------------------------------
FROM debian:bookworm-slim
# tini runs as process 1 and forwards SIGTERM; without an init process the
# kernel ignores SIGTERM for pid 1 and `docker stop` waits ten seconds for a
# SIGKILL. Stratum itself does not trap signals (the crate forbids unsafe
# code and has no signal dependency), so a stop ends the process abruptly and
# relies on log recovery at the next start.
RUN apt-get update \
 && apt-get install -y --no-install-recommends tini \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --create-home --home-dir /data --shell /usr/sbin/nologin stratum
COPY --from=build /src/target/release/stratum /usr/local/bin/stratum
USER stratum
WORKDIR /data
VOLUME ["/data"]
EXPOSE 7878

# `stratum client` talks to the running server; PING answers PONG.
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
  CMD ["stratum", "client", "--addr", "127.0.0.1:7878", "PING"]

ENTRYPOINT ["tini", "--", "stratum", "--path", "/data/db"]
CMD ["serve", "--addr", "0.0.0.0:7878"]
