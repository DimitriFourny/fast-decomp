#!/bin/bash
# usage: selfcheck_all.sh [--quick] [--seeds N] [--jobs N] [--tiers "small bin big msvc"] [--log DIR] [FAST_DECOMP]
#
# The routine validity check, run after every change that is merged: `fast-decomp selfcheck` (every
# checker on every function, docs/internals/PIPELINE.md "Verify mode") on every x86-64 binary of the
# corpus tiers small/, bin/ and big/ ($FD_CORPUS, default ./corpus of the checkout; see
# docs/CONTRIBUTING.md for what the corpus holds), and, when the directory exists, on the
# executables of msvc/*/ without their PDBs (`--no-debug`: as a stripped game would be). Prints one
# line per binary, PASS or FAIL with the counts and the time, and under a FAIL line the failing
# functions with
# their first diagnostic; the full output of each selfcheck goes to the log directory. Exit
# status 1 if any binary fails, 2 on bad usage.
#
# $FD_WRAP, when set, is a command put in front of every selfcheck of small/ and bin/ (a memory
# cap, e.g. "systemd-run --user --scope -q -p MemoryMax=3G"); $FD_WRAP_BIG likewise for big/ and
# msvc/ (default: $FD_WRAP), where a larger cap may be needed. --quick checks a deterministic
# sample of 20,000 functions of the two largest inputs, big/zig and big/bun (`selfcheck
# --sample`), and everything else in full. --seeds N passes the number of random states per
# checker (default 4), --jobs N the number of threads (default one per CPU); --tiers limits the
# run to some tiers.
#
# FAST_DECOMP defaults to target/release/fast-decomp of the checkout the script is in.
set -uo pipefail

here=$(cd "$(dirname "$0")/.." && pwd)
corpus=${FD_CORPUS:-$here/corpus}
read -ra wrap <<<"${FD_WRAP:-}"
read -ra wrap_big <<<"${FD_WRAP_BIG:-${FD_WRAP:-}}"
jobs=()
bin=$here/target/release/fast-decomp
quick=0
tiers="small bin big"
[ -d "$corpus/msvc" ] && tiers="$tiers msvc"
seeds=()
log=
while [ $# -gt 0 ]; do
    case $1 in
        --quick) quick=1 ;;
        --seeds) seeds=(--seeds "$2"); shift ;;
        --jobs) jobs=(--jobs "$2"); shift ;;
        --log) log=$2; shift ;;
        --tiers) tiers=$2; shift ;;
        -h|--help) sed -n '2,22p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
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
    files=("$corpus/$tier"/*)
    debug=()
    if [ "$tier" = msvc ]; then
        # Each input is a directory of its release's files; the PDBs next to them are not read.
        files=("$corpus/$tier"/*/*.exe)
        debug=(--no-debug)
    fi
    for file in "${files[@]}"; do
        [ -f "$file" ] && is_x86_64 "$file" || continue
        name=$tier/$(basename "$file")
        wrapper=("${wrap[@]}")
        [ "$tier" = big ] || [ "$tier" = msvc ] && wrapper=("${wrap_big[@]}")
        sample=()
        if [ $quick = 1 ] && { [ "$name" = big/zig ] || [ "$name" = big/bun ]; }; then
            sample=(--sample 20000)
        fi
        out=$log/$(basename "$file").log
        t0=$(date +%s)
        "${wrapper[@]}" "$bin" selfcheck "$file" "${debug[@]}" "${jobs[@]}" "${sample[@]}" "${seeds[@]}" >"$out" 2>&1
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
