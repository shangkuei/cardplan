# The cardplan-bench image: builds the benchmark binary in release mode and runs it on a
# slim Debian. scripts/bench.sh builds and runs it with the CPU and memory limits.
FROM rust:1-slim-trixie AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p cardplan-server --bin cardplan-bench

FROM debian:trixie-slim
COPY --from=build /src/target/release/cardplan-bench /usr/local/bin/cardplan-bench
ENTRYPOINT ["cardplan-bench"]
