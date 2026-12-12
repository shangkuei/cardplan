# syntax=docker/dockerfile:1
# The cardplan-bench image: builds the benchmark binary in release mode and runs it on a
# slim Debian. scripts/bench.sh builds and runs it with the CPU and memory limits.
FROM rust:1-slim-trixie AS build
WORKDIR /src
COPY . .
# The image's own toolchain builds it: the repository's toolchain file would make rustup
# fetch another one with components the benchmark does not need. The caches keep
# dependencies built between runs.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    rm rust-toolchain.toml \
    && cargo build --release --locked -p cardplan-server --bin cardplan-bench \
    && cp target/release/cardplan-bench /cardplan-bench

FROM debian:trixie-slim
COPY --from=build /cardplan-bench /usr/local/bin/cardplan-bench
ENTRYPOINT ["cardplan-bench"]
