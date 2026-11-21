#!/bin/sh
# Rebuilds the committed fixtures. Needs zig (cross compiler and lld) and GNU ld with the i386pep
# emulation (Debian's binutils has it). Run from this directory.
#
#   pe-lld.exe    PE32+ x86-64 linked by lld through zig: no COFF symbol table
#   pe-gnu.exe    PE32+ x86-64 compiled by zig, linked by GNU ld as mingw does: COFF symbol table
#   macho-arm64   Mach-O arm64 linked by zig: LC_DYLD_INFO_ONLY rebase/bind opcodes, export trie
set -eu
ZIG=${ZIG:-$HOME/.local/opt/zig/ziglang/zig}

"$ZIG" cc -target x86_64-windows-gnu -g0 -O1 -nostdlib -Wl,-e,entry pe-lld.c -lkernel32 -o pe-lld.exe
rm -f pe-lld.pdb pe-lld.lib

"$ZIG" cc -target x86_64-windows-gnu -g0 -O1 -c pe-gnu.c -o pe-gnu.obj
ld -m i386pep -e entry --subsystem console --no-insert-timestamp pe-gnu.obj -o pe-gnu.exe
rm -f pe-gnu.obj

"$ZIG" cc -target aarch64-macos -g0 -O1 macho-arm64.c -o macho-arm64
