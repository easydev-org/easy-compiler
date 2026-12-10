#!/usr/bin/env bash
# Honest perf comparison: Flint work-loop vs gcc -O0/-O2 on the same host.
set -e
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release --bin easyc >/dev/null 2>&1 || cargo build --bin easyc >/dev/null 2>&1
EASYC=${EASYC:-./target/release/easyc}
[ -x "$EASYC" ] || EASYC=./target/debug/easyc
$EASYC bench/perf.fl -o /tmp/perf.fl_elf --target linux >/dev/null
chmod +x /tmp/perf.fl_elf
gcc -O0 -o /tmp/perf_o0 bench/perf.c
gcc -O2 -o /tmp/perf_o2 bench/perf.c
timeit(){ local t0=$(date +%s.%N); "$@" >/dev/null 2>&1; local t1=$(date +%s.%N); awk "BEGIN{printf \"%.1f\", ($t1-$t0)*1000}"; }
echo "work-loop (sum i*i, 200M iters), ms:"
echo "  Flint (cranelift opt=speed): $(timeit /tmp/perf.fl_elf)"
echo "  gcc -O0:                     $(timeit /tmp/perf_o0)"
echo "  gcc -O2:                     $(timeit /tmp/perf_o2)"
