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
#   --out DIR      where report.json goes (default target/bench in the repository)
#   BENCH FLAGS    passed on to cardplan-bench, such as --seed 2 or --iterations 200
#
# The database lives on a Docker volume made for the run, not on a host bind mount, so
# its disk behaves like a pod's volume rather than a shared folder. Exits 0 when every
# item meets its limit, 1 when one misses it, and 2 on any other failure (a bad option,
# a failed image build, an error in the run).
set -uo pipefail

fail() { echo "bench.sh: $*" >&2; exit 2; }
absolute() { [[ "$1" = /* ]] && echo "$1" || echo "$PWD/$1"; }

repo=$(cd "$(dirname "$0")/.." && pwd) || fail "cannot find the repository"
cpus=1
memory=512m
binary=
out=$repo/target/bench
while (($#)); do
  case "$1" in
    --cpus | --memory | --binary | --out)
      (($# >= 2)) || fail "$1 needs a value"
      case "$1" in
        --cpus) cpus=$2 ;;
        --memory) memory=$2 ;;
        --binary) binary=$(absolute "$2") ;;
        --out) out=$(absolute "$2") ;;
      esac
      shift 2
      ;;
    --) shift; break ;;
    *) fail "unknown option $1; see the top of $0" ;;
  esac
done

for flag in "$@"; do
  case "$flag" in --db | --json) fail "$flag is set by this script; use --out for the report" ;; esac
done

[[ "$out$binary" != *,* ]] || fail "--out and --binary paths may not contain a comma"
docker info > /dev/null 2>&1 || fail "cannot reach Docker"
mkdir -p "$out" || fail "cannot create $out"
# A run that fails leaves no report, rather than the last run's.
rm -f "$out/report.json"
run=(docker run --rm --init --cpus "$cpus" --memory "$memory" --memory-swap "$memory"
  --env "CARDPLAN_BENCH_LIMITS=--cpus $cpus --memory $memory"
  --mount type=volume,dst=/work --mount "type=bind,src=$out,dst=/out")

if [[ -n "$binary" ]]; then
  [[ -f "$binary" ]] || fail "no file at $binary"
  # An emulated binary runs several times slower: it must match the Docker host.
  elf=$(od -An -tx1 -j18 -N2 "$binary" | tr -d ' \n')
  case "$elf:$(docker info --format '{{.Architecture}}')" in
    3e00:x86_64 | b700:aarch64) ;;
    *) fail "$binary is not a Linux binary for the Docker host's architecture" ;;
  esac
  image=debian:trixie-slim
  run+=(--mount "type=bind,src=$binary,dst=/usr/local/bin/cardplan-bench,readonly"
    --entrypoint /usr/local/bin/cardplan-bench)
else
  image=cardplan-bench
  docker build --pull -f "$repo/scripts/bench/Dockerfile" -t "$image" "$repo" || fail "the image build failed"
fi

echo "bench.sh: --cpus $cpus --memory $memory ($image)" >&2
"${run[@]}" "$image" --db /work/bench.db --json /out/report.json "$@"
status=$?
# cardplan-bench exits 0 or 1 for its verdict and 2 on its own errors.
case $status in
  0 | 2) ;;
  # Without a report, the run stopped before its verdict (such as a binary that cannot start).
  1) [[ -f "$out/report.json" ]] || fail "the run stopped before it measured anything" ;;
  130 | 143) fail "interrupted (status $status)" ;;
  137) fail "the container was killed (status 137), most likely out of memory at --memory $memory" ;;
  125 | 126 | 127) fail "docker run failed with status $status" ;;
  *) fail "cardplan-bench crashed with status $status" ;;
esac
exit "$status"
