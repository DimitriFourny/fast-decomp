#!/bin/bash
# usage: selfcheck_all.sh [--quick] [--seeds N] [--tiers "small bin big"] [--log DIR] [FAST_DECOMP]
#
# The routine validity check, run after every merge: `fast-decomp selfcheck` (every checker on
# every function, PIPELINE.md "Verify mode") on every x86-64 binary of the corpus tiers small/,
# bin/ and big/ ($FD_CORPUS, default /home/debian/fd-work/corpus). Prints one line per binary,
# PASS or FAIL with the counts and the time, and under a FAIL line the failing functions with
# their first diagnostic; the full output of each selfcheck goes to the log directory. Exit
# status 1 if any binary fails, 2 on bad usage.
#
# Every selfcheck runs under the memory wrapper ($FD_HEAVY, default fd-work's tools/heavy; big/
# with -m 6G). --quick checks a deterministic sample of 20,000 functions of the two largest
# inputs, big/zig and big/bun (`selfcheck --sample`), and everything else in full. --seeds N
# passes the number of random states per checker (default 4); --tiers limits the run to some
# tiers.
#
# FAST_DECOMP defaults to target/release/fast-decomp of the checkout the script is in.
set -uo pipefail

corpus=${FD_CORPUS:-/home/debian/fd-work/corpus}
heavy=${FD_HEAVY:-/home/debian/fd-work/tools/heavy}
here=$(cd "$(dirname "$0")/.." && pwd)
bin=$here/target/release/fast-decomp
quick=0
tiers="small bin big"
seeds=()
log=
while [ $# -gt 0 ]; do
    case $1 in
        --quick) quick=1 ;;
        --seeds) seeds=(--seeds "$2"); shift ;;
        --log) log=$2; shift ;;
        --tiers) tiers=$2; shift ;;
        -h|--help) sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        -*) echo "selfcheck_all.sh: unknown option $1" >&2; exit 2 ;;
        *) bin=$1 ;;
    esac
    shift
done
if [ ! -x "$bin" ]; then
    echo "selfcheck_all.sh: $bin is not an executable (build it: cargo build --release -p fd-cli)" >&2
    exit 2
fi
if [ ! -d "$corpus" ]; then
    echo "selfcheck_all.sh: no corpus at $corpus (set FD_CORPUS)" >&2
    exit 2
fi
if [ -z "$log" ]; then
    log=$(mktemp -d "${TMPDIR:-/tmp}/selfcheck_all.XXXXXX")
fi
mkdir -p "$log"

# Whether FILE is an x86-64 ELF or PE image: what fast-decomp decompiles.
is_x86_64() {
    local magic
    magic=$(od -An -tx1 -N4 "$1" 2>/dev/null | tr -d ' \n')
    case $magic in
        7f454c46) [ "$(od -An -tx1 -j18 -N2 "$1" | tr -d ' \n')" = 3e00 ] ;;
        4d5a*)
            local pe
            pe=$(od -An -tu4 -j60 -N4 "$1" | tr -d ' ')
            [ "$(od -An -tx1 -j$((pe + 4)) -N2 "$1" | tr -d ' \n')" = 6486 ] ;;
        *) return 1 ;;
    esac
}

status=0
start=$(date +%s)
for tier in $tiers; do
    for file in "$corpus/$tier"/*; do
        [ -f "$file" ] && is_x86_64 "$file" || continue
        name=$tier/$(basename "$file")
        memory=()
        [ "$tier" = big ] && memory=(-m 6G)
        sample=()
        if [ $quick = 1 ] && { [ "$name" = big/zig ] || [ "$name" = big/bun ]; }; then
            sample=(--sample 20000)
        fi
        out=$log/$(basename "$file").log
        t0=$(date +%s)
        "$heavy" "${memory[@]}" "$bin" selfcheck "$file" --jobs 6 "${sample[@]}" "${seeds[@]}" >"$out" 2>&1
        code=$?
        t=$(($(date +%s) - t0))
        summary=$(grep "^selfcheck " "$out" | tail -n 1 | sed 's/^selfcheck [^:]*: //; s/; [0-9.]* s$//')
        if [ $code = 0 ] && tail -n 1 "$out" | grep -qx PASS; then
            echo "PASS $name: ${summary:-?} (${t} s)"
        else
            status=1
            echo "FAIL $name: ${summary:-exit status $code, see $out} (${t} s)"
            # Each failing function with its first internal error (a check that failed).
            awk '/^FAIL 0x/ { if (f != "") print "    " f; f = $0; next }
                 f != "" && /error\[internal\]/ { sub(/^ +/, ""); print "    " f "  " $0; f = "" }
                 END { if (f != "") print "    " f }' "$out" | head -n 50
            n=$(grep -c '^FAIL 0x' "$out")
            [ "$n" -gt 50 ] && echo "    ... $((n - 50)) more in $out"
        fi
    done
done
echo "$( [ $status = 0 ] && echo PASS || echo FAIL ) all ($(($(date +%s) - start)) s; logs in $log)"
exit $status
