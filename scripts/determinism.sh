#!/bin/bash
# usage: determinism.sh [--jobs "A B"] [--with-pdb] [--work DIR] [--keep] [--bin FAST_DECOMP] [INPUT...]
#
# The determinism check: an export is byte-identical for any number of threads
# (docs/internals/PIPELINE.md, "Determinism"). Exports each input twice, with --jobs A and --jobs B
# (default 6 and 2), and compares the two export directories file by file, every file: the
# function texts, index.tsv, diagnostics.tsv, the data files, types.h. Prints one line per input,
# SAME or DIFFERENT with the number of files and the times, and under a DIFFERENT line the
# differing files with the first lines of their difference; a last line `SAME all` or
# `DIFFERENT all`. Exit status 1 if any input differs, 2 on bad usage.
#
# Without INPUT: the executables of $FD_CORPUS/msvc/*/ without their PDBs (`--no-debug`, as
# scripts/selfcheck_all.sh checks them; with --with-pdb also once with the PDB next to them) and
# $FD_CORPUS/big/godot-win64.exe, those that exist. Every export runs with --no-project;
# $FD_EXPORT_FLAGS adds flags to every export. $FD_WRAP, when set, is put in front of every export
# (a memory cap, e.g. "tools/heavy -m 6G": a large input takes about a gigabyte).
#
# Disk: the two exports of one input exist at the same time (Godot: about 1.8 GB), in the work
# directory (--work, default a new directory under $TMPDIR), and are deleted after the comparison
# unless --keep is given and they differ.
#
# FAST_DECOMP defaults to target/release/fast-decomp of the checkout the script is in.
set -uo pipefail

here=$(cd "$(dirname "$0")/.." && pwd)
corpus=${FD_CORPUS:-$here/corpus}
read -ra wrap <<<"${FD_WRAP:-}"
read -ra extra <<<"${FD_EXPORT_FLAGS:-}"
bin=$here/target/release/fast-decomp
jobs_a=6 jobs_b=2
with_pdb=0 keep=0 work=
inputs=()
while [ $# -gt 0 ]; do
    case $1 in
        --jobs) read -r jobs_a jobs_b <<<"$2"; shift ;;
        --with-pdb) with_pdb=1 ;;
        --work) work=$2; shift ;;
        --keep) keep=1 ;;
        --bin) bin=$2; shift ;;
        -h|--help) sed -n '2,23p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        -*) echo "determinism.sh: unknown option $1" >&2; exit 2 ;;
        *) inputs+=("|$1") ;;
    esac
    shift
done
if [ ! -x "$bin" ]; then
    echo "determinism.sh: $bin is not an executable (build it: cargo build --release -p fd-cli)" >&2
    exit 2
fi
if [ -z "$jobs_a" ] || [ -z "$jobs_b" ] || [ "$jobs_a" = "$jobs_b" ]; then
    echo "determinism.sh: --jobs takes two different thread counts, e.g. --jobs \"6 2\"" >&2
    exit 2
fi
# Each input is FLAGS|PATH.
if [ ${#inputs[@]} = 0 ]; then
    for exe in "$corpus"/msvc/*/*.exe; do
        [ -f "$exe" ] || continue
        inputs+=("--no-debug|$exe")
        [ $with_pdb = 1 ] && inputs+=("|$exe")
    done
    [ -e "$corpus/big/godot-win64.exe" ] && inputs+=("|$corpus/big/godot-win64.exe")
    if [ ${#inputs[@]} = 0 ]; then
        echo "determinism.sh: no inputs given and none found under $corpus (set FD_CORPUS)" >&2
        exit 2
    fi
fi
if [ -z "$work" ]; then
    work=$(mktemp -d "${TMPDIR:-/tmp}/determinism.XXXXXX")
fi
mkdir -p "$work"

status=0
start=$(date +%s)
for item in "${inputs[@]}"; do
    read -ra flags <<<"${item%%|*}"
    input=${item#*|}
    name=$(basename "$input")${flags[*]:+ (${flags[*]})}
    dirs=()
    times=()
    failed=
    for jobs in "$jobs_a" "$jobs_b"; do
        dir=$work/$(basename "$input").jobs$jobs
        rm -rf "$dir"
        t0=$(date +%s)
        if ! "${wrap[@]}" "$bin" export "$input" --out "$dir" --jobs "$jobs" --no-project \
            "${flags[@]}" "${extra[@]}" >"$dir.log" 2>&1; then
            failed="export --jobs $jobs failed, see $dir.log"
        fi
        times+=("$(($(date +%s) - t0)) s")
        dirs+=("$dir")
    done
    files=$(find "${dirs[0]}" -type f 2>/dev/null | wc -l)
    if [ -n "$failed" ]; then
        status=1
        echo "FAILED $name: $failed"
        continue
    fi
    differing=$(diff -rq "${dirs[0]}" "${dirs[1]}" 2>&1)
    if [ -z "$differing" ]; then
        echo "SAME $name: $files files (--jobs $jobs_a ${times[0]}, --jobs $jobs_b ${times[1]})"
        rm -rf "${dirs[@]}" "${dirs[0]}.log" "${dirs[1]}.log"
        continue
    fi
    status=1
    n=$(printf '%s\n' "$differing" | wc -l)
    echo "DIFFERENT $name: $n of $files files (--jobs $jobs_a ${times[0]}, --jobs $jobs_b ${times[1]})"
    printf '%s\n' "$differing" | head -n 20 | while read -r line; do
        echo "    $line"
        if [[ $line =~ ^Files\ (.*)\ and\ (.*)\ differ$ ]]; then
            diff "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}" | head -n 6 | cut -c1-240 | sed 's/^/        /'
        fi
    done
    [ "$n" -gt 20 ] && echo "    ... $((n - 20)) more"
    if [ $keep = 1 ]; then
        echo "    kept: ${dirs[0]} ${dirs[1]}"
    else
        rm -rf "${dirs[@]}" "${dirs[0]}.log" "${dirs[1]}.log"
    fi
done
echo "$( [ $status = 0 ] && echo SAME || echo DIFFERENT ) all ($(($(date +%s) - start)) s; --jobs $jobs_a against --jobs $jobs_b)"
exit $status
