#!/bin/bash
# Rebuilds the shipped signature files of crates/fd-libid/data/msvc/ (docs/internals/LIBID.md,
# section 7; provenance in crates/fd-libdata/NOTICE.md).
#
# usage: build-data.sh FAST_DECOMP CORPUS DLLS OUT
#   FAST_DECOMP  a release build of fast-decomp
#   CORPUS       $FD_CORPUS (its msvc/ directory: the six MSVC inputs with their PDBs)
#   DLLS         what fetch-dlls.py wrote (vc14_runtime-<version>/ with each DLL and its PDB)
#   OUT          where the files go (crates/fd-libid/data/msvc)
#   WORK         (environment, optional) a directory for the intermediate files
#
# Per input program: one file of its whole runtime, split into its toolset's libraries (`vc`)
# and the UCRT's (`ucrt`); per runtime DLL build: one file of every DLL (`--whole`). Then one
# shipped file per component and build: the vc files of one toolset with the DLLs of that
# toolset, the UCRT files of one UCRT build.
set -euo pipefail
FD=$1 CORPUS=$2 DLLS=$3 OUT=$4
M=$CORPUS/msvc
WORK=${WORK:-$(mktemp -d)}
mkdir -p "$WORK/prog" "$WORK/comp" "$WORK/dll" "$OUT"
INPUTS="openttd:openttd-14.1/openttd.exe:openttd-14.1/openttd.pdb
openrct2:openrct2-0.5.7/openrct2.exe:openrct2-0.5.7/openrct2-win.pdb
gzdoom:gzdoom-4.7.1/gzdoom.exe:gzdoom-4.7.1/gzdoomrd.pdb
sumatra:sumatrapdf-3.6.1/SumatraPDF-3.6.1-64.exe:sumatrapdf-3.6.1/SumatraPDF.pdb
obs64:obs-studio-33.0.3/obs64.exe:obs-studio-33.0.3/obs64.pdb
obsbp:obs-studio-33.0.3/obs-browser-page.exe:obs-studio-33.0.3/obs-browser-page.pdb"
for line in $INPUTS; do
    IFS=: read -r label exe pdb <<< "$line"
    "$FD" libsig build "$M/$exe" --pdb "$M/$pdb" -o "$WORK/prog/$label.libsig" \
        --origin "$(basename "$exe") ($label of the corpus, scripts/corpus/fetch_msvc.py) with its PDB" > /dev/null
    libs=$("$FD" libsig info "$WORK/prog/$label.libsig" | sed -n 's/^  library \([^:]*\):.*/\1/p' | grep -v '^-$' || true)
    vc=$(echo "$libs" | grep -v ucrt | paste -sd, || true)
    [ -n "$vc" ] && "$FD" libsig merge -o "$WORK/comp/$label-vc.libsig" --library "$vc" "$WORK/prog/$label.libsig" > /dev/null
    if echo "$libs" | grep -q ucrt; then
        "$FD" libsig merge -o "$WORK/comp/$label-ucrt.libsig" --library libucrt "$WORK/prog/$label.libsig" > /dev/null
    fi
done
for dir in "$DLLS"/vc14_runtime-*/; do
    version=$(basename "$dir"); version=${version#vc14_runtime-}
    files=()
    for dll in "$dir"*.dll; do
        leaf=$(basename "$dll" .dll)
        [ -f "$dir$leaf.pdb" ] || continue
        name=$(basename "$dll" | tr 'A-Z' 'a-z')
        "$FD" libsig build "$dll" --pdb "$dir$leaf.pdb" --whole "$name" -o "$WORK/dll/$version-$leaf.libsig" \
            --origin "$name $version (conda-forge vc14_runtime) with its PDB from msdl.microsoft.com" > /dev/null
        files+=("$WORK/dll/$version-$leaf.libsig")
    done
    "$FD" libsig merge -o "$WORK/comp/dll-$version-vc.libsig" "${files[@]}" > /dev/null
done
# One shipped file per component and toolset (vc) or build (ucrt).
declare -A groups
for f in "$WORK"/comp/*.libsig; do
    info=$("$FD" libsig info "$f")
    component=$(echo "$info" | sed -n 's/.*component \([a-z]*\);.*/\1/p')
    if [ "$component" = vc ]; then
        key="vc-$(echo "$info" | sed -n 's/.*; toolsets \([0-9.]*\).*/\1/p')"
    else
        key="ucrt-$(echo "$info" | sed -n 's/.*; builds \([0-9.]*\).*/\1/p')"
    fi
    groups[$key]+=" $f"
done
rm -f "$OUT"/*.libsig
for key in $(echo "${!groups[@]}" | tr ' ' '\n' | sort); do
    # shellcheck disable=SC2086
    "$FD" libsig merge -o "$OUT/msvc-$key.libsig" ${groups[$key]}
done
"$FD" libsig info "$OUT"/*.libsig
