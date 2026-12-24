# The benchmark's images (tools/bench.sh, docs/benchmarks.md): the server's binary and the
# benchmark's, built as the server's image builds them, on the same compiler, and Postgres 17
# with `tc` to add network latency in front of it.

FROM rust:1.100-slim-trixie@sha256:bdf548b9314415469f081d13981d641e7720fb716ca288af2006993cdf8fd819 AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY .sqlx .sqlx
COPY crates crates
ENV SQLX_OFFLINE=true
RUN --mount=type=cache,target=/usr/local/cargo/registry \
  --mount=type=cache,target=/src/target \
  cargo build --release --locked --bin tidegate --bin tidegate-bench \
  && cp target/release/tidegate target/release/tidegate-bench /usr/local/bin/

# Both binaries, on the build's Debian, with a shell for the script to drive them, and the
# certificate authorities the server's HTTP client needs to start.
FROM debian:trixie-slim AS bins
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /usr/local/bin/tidegate /usr/local/bin/tidegate-bench /usr/local/bin/

# Postgres 17, with iproute2 for `tc netem`.
FROM postgres:17@sha256:00bac32e99d4924150fa2a55aa5ae7ef0cea493b04f9484af55219ca20152a57 AS postgres
RUN apt-get update && apt-get install -y --no-install-recommends iproute2 && rm -rf /var/lib/apt/lists/*
