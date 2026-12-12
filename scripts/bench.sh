#!/usr/bin/env bash
# Runs cardplan-bench in a Docker container with fixed CPU and memory limits: loads the
# seeded 10,000-card data set into a new database inside the container and measures the
# server's response times. Prints the results table; writes report.json to --out.
#
#   scripts/bench.sh [--cpus N] [--memory SIZE] [--binary PATH] [--out DIR] [-- BENCH FLAGS]
#
#   --cpus N       CPU limit of the container (default 1)
#   --memory SIZE  memory limit, swap included (default 512m)
#   --binary PATH  run this prebuilt Linux cardplan-bench instead of building the image
#   --out DIR      where report.json goes (default target/bench)
#   BENCH FLAGS    passed on to cardplan-bench, such as --seed 2 or --iterations 200
#
# The database lives on a Docker volume made for the run, not on a host bind mount, so
# its disk behaves like a pod's volume rather than a shared folder. Exits as
# cardplan-bench does: 0 when every item meets its limit, 1 when one misses it.
set -euo pipefail

cd "$(dirname "$0")/.."

cpus=1
memory=512m
binary=
out=target/bench
while (($#)); do
  case "$1" in
    --cpus) cpus=$2; shift 2 ;;
    --memory) memory=$2; shift 2 ;;
    --binary) binary=$2; shift 2 ;;
    --out) out=$2; shift 2 ;;
    --) shift; break ;;
    *) echo "unknown option $1; see the top of $0" >&2; exit 2 ;;
  esac
done

mkdir -p "$out"
out=$(cd "$out" && pwd)
run=(docker run --rm --cpus "$cpus" --memory "$memory" --memory-swap "$memory"
  --mount type=volume,dst=/work --mount "type=bind,src=$out,dst=/out")

if [[ -n "$binary" ]]; then
  binary=$(cd "$(dirname "$binary")" && pwd)/$(basename "$binary")
  image=debian:trixie-slim
  run+=(--mount "type=bind,src=$binary,dst=/usr/local/bin/cardplan-bench,readonly"
    --entrypoint /usr/local/bin/cardplan-bench)
else
  image=cardplan-bench
  docker build -f scripts/bench/Dockerfile -t "$image" .
fi

echo "cardplan-bench: --cpus $cpus --memory $memory ($image)" >&2
"${run[@]}" "$image" --db /work/bench.db --json /out/report.json "$@"
