#!/bin/bash
# usage: export_diff.sh OLD_BINARY NEW_BINARY WORKDIR FILE...
#
# Exports every FILE with both builds of fast-decomp (`export --out DIR --jobs 6`) and compares the
# exports file by file. Only one export exists on disk at a time: each is reduced to a manifest of
# per-file checksums (cached in WORKDIR per binary checksum and input, so the old build's exports
# are made once) and deleted. Prints the differing files per input; exit status 1 if any differ.
# FD_EXPORT_FLAGS adds flags to both exports (e.g. "--single-file" is not supported: directory
# exports only). An export of a large input (corpus big/) takes about a gigabyte of memory.
set -euo pipefail
old=$1 new=$2 work=$3
shift 3
mkdir -p "$work"
manifest() { # binary input -> manifest path (made if missing)
    local bin=$1 input=$2 key out dir
    key=$( (sha1sum <"$bin"; echo "$input ${FD_EXPORT_FLAGS:-}") | sha1sum | cut -c1-16)
    out="$work/$(basename "$input").$key.manifest"
    if [ ! -s "$out" ]; then
        dir="$work/export.$$"
        rm -rf "$dir"
        # shellcheck disable=SC2086
        "$bin" export "$input" --out "$dir" --jobs 6 ${FD_EXPORT_FLAGS:-} >&2
        (cd "$dir" && find . -type f -print0 | sort -z | xargs -0 md5sum) >"$out.tmp"
        rm -rf "$dir"
        mv "$out.tmp" "$out"
    fi
    echo "$out"
}
status=0
for input in "$@"; do
    a=$(manifest "$old" "$input")
    b=$(manifest "$new" "$input")
    if cmp -s "$a" "$b"; then
        echo "same: $input ($(wc -l <"$a") files)"
    else
        status=1
        n=$(diff "$a" "$b" | grep -c '^>' || true)
        echo "DIFFERENT: $input ($n of $(wc -l <"$a") files differ)"
        diff "$a" "$b" | grep '^>' | awk '{print "  " $3}' | head -20 || true
    fi
done
exit $status
