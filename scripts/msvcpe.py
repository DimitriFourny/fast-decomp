#!/usr/bin/env python3
"""Readers for MSVC-built PE images and their PDBs, for the ground-truth scripts.

usage: msvcpe.py pe IMAGE            the build facts of a PE (JSON)
       msvcpe.py pdb FILE.pdb        the identity and DBI facts of a PDB (JSON)
       msvcpe.py match IMAGE PDB     exit 0 when the PDB is the image's (GUID and age), else 1

A library for `pdb_truth.py`, `pdb_lines.py`, `libsig_survey.py` and
`corpus/fetch_msvc.py`, independent of fast-decomp's own reader (crates/fd-names/src/pdb.rs):
standard library only, every offset checked, reads untrusted files without executing anything.

PE: headers, sections, the Rich record (Microsoft's linker writes it; its entries are
(product id, build, count) of every tool that made an object), imports, the debug directory
(CodeView RSDS: PDB GUID, age, path; POGO; VC feature counts), the load configuration (CFG flags),
`.pdata`, base relocations.

PDB (MSF 7.00): the stream directory, the information stream (GUID, age, named streams), the
DBI stream (module list with object and library names, section contributions, section headers),
module symbol streams (procedures, S_COMPILE3, S_BUILDINFO), C13 line information, the public
symbols, the type (TPI) and id (IPI) streams for prototypes and build command lines.
Formats: LLVM's "The PDB File Format" pages and Microsoft's microsoft-pdb repository (cvinfo.h).
"""
import json
import struct
import sys


class FormatError(Exception):
    pass


def u16(b, o):
    if o < 0 or o + 2 > len(b):
        raise FormatError(f"read past end at {o:#x}")
    return struct.unpack_from("<H", b, o)[0]


def u32(b, o):
    if o < 0 or o + 4 > len(b):
        raise FormatError(f"read past end at {o:#x}")
    return struct.unpack_from("<I", b, o)[0]


def i32(b, o):
    if o < 0 or o + 4 > len(b):
        raise FormatError(f"read past end at {o:#x}")
    return struct.unpack_from("<i", b, o)[0]


def u64(b, o):
    if o < 0 or o + 8 > len(b):
        raise FormatError(f"read past end at {o:#x}")
    return struct.unpack_from("<Q", b, o)[0]


def cstr(b, o, limit=1 << 16):
    end = b.find(b"\0", o, min(len(b), o + limit))
    if o < 0 or end < 0:
        raise FormatError(f"unterminated string at {o:#x}")
    return b[o:end].decode("utf-8", "replace"), end + 1


def guid_text(g):
    """The GUID as Windows prints it (first three fields little-endian)."""
    d1, d2, d3 = struct.unpack_from("<IHH", g, 0)
    return f"{d1:08X}-{d2:04X}-{d3:04X}-{g[8:10].hex().upper()}-{g[10:16].hex().upper()}"


def symbol_server_id(g, age):
    """The directory name a symbol server files the PDB under: GUID without dashes, then age in hex."""
    return guid_text(g).replace("-", "") + f"{age:X}"


# ---------------------------------------------------------------- PE

# Product ids of the Rich record for Visual Studio 2015 and later (all of them say 14.00; the
# build number tells the versions apart). From the public lists of comp ids (richprint).
RICH_PRODUCTS = {
    0x00FD: "AliasObj", 0x00FE: "Cvtpgd", 0x00FF: "Cvtres", 0x0100: "Export", 0x0101: "Implib",
    0x0102: "Linker", 0x0103: "Masm", 0x0104: "Utc_C", 0x0105: "Utc_CPP", 0x0106: "Utc_CVTCIL_C",
    0x0107: "Utc_CVTCIL_CPP", 0x0108: "Utc_LTCG_C", 0x0109: "Utc_LTCG_CPP", 0x010A: "Utc_LTCG_MSIL",
    0x010B: "Utc_POGO_I_C", 0x010C: "Utc_POGO_I_CPP", 0x010D: "Utc_POGO_O_C", 0x010E: "Utc_POGO_O_CPP",
    0x0001: "Import", 0x0000: "Unmarked",
}


class Section:
    __slots__ = ("name", "rva", "vsize", "raw", "rawsize", "flags")

    def __init__(self, name, rva, vsize, raw, rawsize, flags):
        self.name, self.rva, self.vsize, self.raw, self.rawsize, self.flags = name, rva, vsize, raw, rawsize, flags

    @property
    def executable(self):
        return bool(self.flags & 0x20000000)


class PE:
    def __init__(self, data):
        self.data = data
        if data[:2] != b"MZ":
            raise FormatError("no MZ header")
        self.lfanew = u32(data, 0x3C)
        if data[self.lfanew:self.lfanew + 4] != b"PE\0\0":
            raise FormatError("no PE signature")
        c = self.lfanew + 4
        self.machine = u16(data, c)
        nsec = u16(data, c + 2)
        self.timestamp = u32(data, c + 4)
        opt_size = u16(data, c + 16)
        self.characteristics = u16(data, c + 18)
        o = c + 20
        magic = u16(data, o)
        if magic != 0x20B:
            raise FormatError(f"not PE32+ (optional header magic {magic:#x})")
        self.linker = (data[o + 2], data[o + 3])
        self.size_of_code = u32(data, o + 4)
        self.entry = u32(data, o + 16)
        self.image_base = u64(data, o + 24)
        self.os_version = (u16(data, o + 40), u16(data, o + 42))
        self.subsystem = u16(data, o + 68)
        self.dll_characteristics = u16(data, o + 70)
        ndirs = u32(data, o + 108)
        self.dirs = []
        for i in range(min(ndirs, 16)):
            self.dirs.append((u32(data, o + 112 + 8 * i), u32(data, o + 116 + 8 * i)))
        while len(self.dirs) < 16:
            self.dirs.append((0, 0))
        s = o + opt_size
        self.sections = []
        for i in range(nsec):
            h = s + 40 * i
            name = data[h:h + 8].rstrip(b"\0").decode("ascii", "replace")
            self.sections.append(Section(name, u32(data, h + 12), u32(data, h + 8), u32(data, h + 20),
                                         u32(data, h + 16), u32(data, h + 36)))

    def rva_to_off(self, rva):
        for s in self.sections:
            if s.rva <= rva < s.rva + max(s.vsize, s.rawsize):
                d = rva - s.rva
                if d >= s.rawsize:
                    return None
                return s.raw + d
        return None

    def read(self, rva, n):
        off = self.rva_to_off(rva)
        if off is None or off + n > len(self.data):
            raise FormatError(f"rva {rva:#x} (+{n}) not in the file")
        return self.data[off:off + n]

    def cstr_at(self, rva):
        off = self.rva_to_off(rva)
        if off is None:
            raise FormatError(f"string rva {rva:#x} not in the file")
        return cstr(self.data, off)[0]

    def section_of(self, rva):
        for s in self.sections:
            if s.rva <= rva < s.rva + max(s.vsize, s.rawsize):
                return s
        return None

    # The Rich record: "DanS" ^ key ... entries ... "Rich" key, between the DOS stub and the PE header.
    def rich(self):
        d = self.data
        end = d.find(b"Rich", 0x40, self.lfanew)
        if end < 0:
            return None
        key = u32(d, end + 4)
        start = None
        for o in range(end - 4, 0x3F, -4):
            if u32(d, o) ^ key == 0x536E6144:  # "DanS"
                start = o
                break
        if start is None:
            return None
        entries = []
        for o in range(start + 16, end, 8):
            comp = u32(d, o) ^ key
            count = u32(d, o + 4) ^ key
            prod, build = comp >> 16, comp & 0xFFFF
            entries.append({"product": RICH_PRODUCTS.get(prod, f"{prod:#06x}"), "product_id": prod,
                            "build": build, "count": count})
        return entries

    def imports(self):
        rva, size = self.dirs[1]
        out = {}
        if not rva:
            return out
        o = rva
        for _ in range(4096):
            desc = self.read(o, 20)
            ilt, _, _, name_rva, iat = struct.unpack("<IIIII", desc)
            if not (ilt or name_rva or iat):
                break
            dll = self.cstr_at(name_rva)
            names = []
            t = ilt or iat
            for k in range(1 << 16):
                v = u64(self.read(t + 8 * k, 8), 0)
                if v == 0:
                    break
                if v >> 63:
                    names.append(f"#{v & 0xFFFF}")
                else:
                    names.append(self.cstr_at((v & 0x7FFFFFFF) + 2))
            out[dll] = names
            o += 20
        return out

    def exports(self):
        rva, size = self.dirs[0]
        if not rva:
            return []
        h = self.read(rva, 40)
        nnames, names_rva = u32(h, 24), u32(h, 32)
        return [self.cstr_at(u32(self.read(names_rva + 4 * i, 4), 0)) for i in range(min(nnames, 1 << 20))]

    def debug_entries(self):
        rva, size = self.dirs[6]
        out = []
        for i in range(min(size // 28, 64)):
            e = self.read(rva + 28 * i, 28)
            typ, dsize, drva, dptr = u32(e, 12), u32(e, 16), u32(e, 20), u32(e, 24)
            out.append((typ, dsize, drva, dptr))
        return out

    def codeview(self):
        """(guid bytes, age, pdb path) of the RSDS record, or None."""
        for typ, dsize, drva, dptr in self.debug_entries():
            if typ == 2 and dsize >= 24 and dptr + dsize <= len(self.data):
                b = self.data[dptr:dptr + dsize]
                if b[:4] == b"RSDS":
                    return b[4:20], u32(b, 20), cstr(b, 24)[0]
        return None

    def vc_feature(self):
        """The IMAGE_DEBUG_TYPE_VC_FEATURE counts (pre-VC11, C/C++, /GS, /sdl, guardN), or None."""
        for typ, dsize, drva, dptr in self.debug_entries():
            if typ == 12 and dsize >= 20:
                v = struct.unpack_from("<5I", self.data, dptr)
                return dict(zip(("pre_vc11", "c_cpp", "gs", "sdl", "guard_n"), v))
        return None

    def load_config(self):
        rva, size = self.dirs[10]
        if not rva:
            return None
        n = u32(self.read(rva, 4), 0)
        b = self.read(rva, min(n, 0x140))
        lc = {"size": n}
        if len(b) >= 0x58:
            lc["security_cookie"] = u64(b, 0x58)
        if len(b) >= 0x94:
            lc["guard_cf_function_count"] = u64(b, 0x88)
            lc["guard_flags"] = u32(b, 0x90)
        return lc

    def pdata(self):
        """(begin, end, unwind) RVAs of the exception directory."""
        rva, size = self.dirs[3]
        if not rva:
            return []
        b = self.read(rva, size - size % 12)
        return [struct.unpack_from("<III", b, k) for k in range(0, len(b), 12)]

    def relocations(self):
        """RVAs of the DIR64 base relocations (the absolute addresses in the image)."""
        rva, size = self.dirs[5]
        out = []
        if not rva:
            return out
        b = self.read(rva, size)
        o = 0
        while o + 8 <= len(b):
            page, bsize = u32(b, o), u32(b, o + 4)
            if bsize < 8:
                break
            for k in range(o + 8, min(o + bsize, len(b)) - 1, 2):
                e = u16(b, k)
                if e >> 12 == 10:
                    out.append(page + (e & 0xFFF))
            o += bsize
        return out

    def facts(self):
        imps = self.imports()
        dlls = sorted(imps)
        lower = [d.lower() for d in dlls]
        crt_dlls = [d for d in dlls if d.lower().startswith(("vcruntime", "msvcp", "ucrtbase", "api-ms-win-crt",
                                                             "concrt", "vccorlib"))]
        cv = self.codeview()
        rich = self.rich()
        lc = self.load_config()
        code = sum(s.vsize for s in self.sections if s.executable)
        return {
            "machine": f"{self.machine:#x}",
            "timestamp": self.timestamp,
            "linker_version": f"{self.linker[0]}.{self.linker[1]:02d}",
            "size_of_code": self.size_of_code,
            "executable_section_bytes": code,
            "sections": [[s.name, f"{s.rva:#x}", s.vsize] for s in self.sections],
            "rich": rich,
            "rich_present": rich is not None,
            "imports": {d: len(v) for d, v in imps.items()},
            "runtime": ("dynamic (/MD)" if any(x.startswith(("vcruntime", "msvcp", "api-ms-win-crt", "ucrtbase"))
                                               for x in lower)
                        else "msvcrt.dll (mingw)" if "msvcrt.dll" in lower else "static (/MT)"),
            "crt_dlls": crt_dlls,
            "codeview": None if cv is None else {"guid": guid_text(cv[0]), "age": cv[1], "pdb": cv[2],
                                                 "symbol_server_id": symbol_server_id(cv[0], cv[1])},
            "vc_feature": self.vc_feature(),
            "dll_characteristics": f"{self.dll_characteristics:#06x}",
            "guard_cf": bool(self.dll_characteristics & 0x4000),
            "load_config": lc,
            "pdata_entries": len(self.pdata()),
            "exports": len(self.exports()),
        }


# ---------------------------------------------------------------- PDB

MSF_MAGIC = b"Microsoft C/C++ MSF 7.00\r\n\x1aDS\0\0\0"


class PDB:
    def __init__(self, data):
        self.data = data
        if data[:32] != MSF_MAGIC:
            raise FormatError("not an MSF 7.00 file")
        bs, _, nblocks, dir_bytes, _, map_addr = struct.unpack_from("<6I", data, 32)
        if bs not in (512, 1024, 2048, 4096) or nblocks * bs > len(data) + bs:
            raise FormatError("bad MSF block size or count")
        self.bs = bs
        ndir_blocks = (dir_bytes + bs - 1) // bs
        dir_block_list = [u32(data, map_addr * bs + 4 * i) for i in range(ndir_blocks)]
        d = b"".join(self._block(b) for b in dir_block_list)[:dir_bytes]
        nstreams = u32(d, 0)
        sizes = [u32(d, 4 + 4 * i) for i in range(nstreams)]
        o = 4 + 4 * nstreams
        self.streams = []
        for sz in sizes:
            if sz == 0xFFFFFFFF:
                self.streams.append([])
                continue
            n = (sz + bs - 1) // bs
            self.streams.append(([u32(d, o + 4 * k) for k in range(n)], sz))
            o += 4 * n
        self._cache = {}
        self._info()
        self._dbi = None

    def _block(self, n):
        o = n * self.bs
        if o + self.bs > len(self.data) + self.bs or o > len(self.data):
            raise FormatError(f"block {n} past end")
        return self.data[o:o + self.bs]

    def stream(self, i):
        if i in self._cache:
            return self._cache[i]
        if i >= len(self.streams) or not self.streams[i]:
            return b""
        blocks, sz = self.streams[i]
        if sz > len(self.data):
            raise FormatError(f"stream {i} larger than the file")
        s = b"".join(self._block(b) for b in blocks)[:sz]
        if i not in (2, 4):  # keep the small ones; type streams are read once
            self._cache[i] = s
        return s

    def _info(self):
        s = self.stream(1)
        self.version, self.signature, self.age = struct.unpack_from("<III", s, 0)
        self.guid = s[12:28]
        nbytes = u32(s, 28)
        names = s[32:32 + nbytes]
        o = 32 + nbytes
        size, cap = u32(s, o), u32(s, o + 4)
        o += 8
        npresent = u32(s, o)
        present = [u32(s, o + 4 + 4 * k) for k in range(npresent)]
        o += 4 + 4 * npresent
        ndeleted = u32(s, o)
        o += 4 + 4 * ndeleted
        self.named = {}
        for bucket in range(cap):
            if bucket // 32 < len(present) and present[bucket // 32] >> (bucket % 32) & 1:
                key, val = u32(s, o), u32(s, o + 4)
                o += 8
                self.named[cstr(names, key)[0]] = val

    def names_buffer(self):
        """The /names string table (file names of line information)."""
        i = self.named.get("/names")
        if i is None:
            return b""
        s = self.stream(i)
        if u32(s, 0) != 0xEFFEEFFE:
            return b""
        n = u32(s, 8)
        return s[12:12 + n]

    # DBI ----------------------------------------------------------
    def dbi(self):
        if self._dbi is not None:
            return self._dbi
        s = self.stream(3)
        if len(s) < 64:
            raise FormatError("no DBI stream")
        h = struct.unpack_from("<iIIHHHHHHiiiiiIiiHHI", s, 0)
        (_, ver, age, gsi, build, psi, pdbdll, symrec, rbld, modsz, scsz, smsz, srcsz, tsmsz, mfc, dbgsz,
         ecsz, flags, machine, _) = h
        r = {"age": age, "global_stream": gsi, "public_stream": psi, "symrec_stream": symrec,
             "build": f"{(build >> 8) & 0x7F}.{build & 0xFF:02d}", "pdb_dll": pdbdll, "flags": flags,
             "incremental": bool(flags & 1), "stripped": bool(flags & 2), "machine": machine}
        o = 64
        mods = []
        end = o + modsz
        while o + 64 <= end:
            sc_sect = u16(s, o + 4)
            flags_m = u16(s, o + 32)
            stream_i = u16(s, o + 34)
            sym_bytes, c11, c13 = u32(s, o + 36), u32(s, o + 40), u32(s, o + 44)
            nfiles = u16(s, o + 48)
            mod_name, p = cstr(s, o + 64)
            obj_name, p = cstr(s, p)
            mods.append({"module": mod_name, "obj": obj_name, "stream": stream_i if stream_i != 0xFFFF else None,
                         "sym_bytes": sym_bytes, "c11_bytes": c11, "c13_bytes": c13, "files": nfiles})
            o = (p + 3) & ~3
        r["modules"] = mods
        # Section contributions
        o = end
        contrib = []
        sc_ver = u32(s, o)
        esz = 32 if sc_ver == 0xEFFE0000 + 20140516 else 28
        p = o + 4
        while p + esz <= o + scsz:
            sect, off, size, ch, mod = u16(s, p), i32(s, p + 4), i32(s, p + 8), u32(s, p + 12), u16(s, p + 16)
            contrib.append((sect, off, size, ch, mod))
            p += esz
        r["contributions"] = contrib
        o += scsz + smsz + srcsz + tsmsz + ecsz
        dbg = [u16(s, o + 2 * k) for k in range(dbgsz // 2)]
        r["debug_streams"] = dbg
        # Section headers (optional debug header entry 5); OMAP (3, 4)
        r["omap"] = len(dbg) > 4 and (dbg[3] != 0xFFFF or dbg[4] != 0xFFFF)
        secs = []
        if len(dbg) > 5 and dbg[5] != 0xFFFF:
            sh = self.stream(dbg[5])
            for k in range(0, len(sh) - 39, 40):
                secs.append((sh[k:k + 8].rstrip(b"\0").decode("ascii", "replace"), u32(sh, k + 12), u32(sh, k + 8)))
        r["sections"] = secs
        self._dbi = r
        return r

    def rva(self, seg, off):
        secs = self.dbi()["sections"]
        if 1 <= seg <= len(secs):
            return secs[seg - 1][1] + off
        return None

    def identity(self):
        return {"guid": guid_text(self.guid), "age": self.age, "dbi_age": self.dbi()["age"],
                "symbol_server_id": symbol_server_id(self.guid, self.age)}

    # Symbols ------------------------------------------------------
    def module_symbols(self, mod):
        """(kind, record bytes after the kind) of a module's symbol substream."""
        if mod["stream"] is None:
            return
        s = self.stream(mod["stream"])
        o, end = 4, min(mod["sym_bytes"], len(s))
        while o + 4 <= end:
            ln, kind = u16(s, o), u16(s, o + 2)
            if ln < 2:
                break
            yield kind, s[o + 4:o + 2 + ln]
            o += 2 + ln

    def module_c13(self, mod):
        if mod["stream"] is None or mod["c13_bytes"] == 0:
            return b""
        s = self.stream(mod["stream"])
        o = mod["sym_bytes"] + mod["c11_bytes"]
        return s[o:o + mod["c13_bytes"]]

    def publics(self):
        """(name, rva, is_function) of the S_PUB32 records."""
        d = self.dbi()
        s = self.stream(d["symrec_stream"])
        o = 0
        out = []
        while o + 4 <= len(s):
            ln, kind = u16(s, o), u16(s, o + 2)
            if ln < 2:
                break
            if kind == 0x110E:
                flags, off, seg = u32(s, o + 4), u32(s, o + 8), u16(s, o + 12)
                name = cstr(s, o + 14)[0]
                rva = self.rva(seg, off)
                if rva is not None:
                    out.append((name, rva, bool(flags & 2)))
            o += 2 + ln
        return out


S_PROCS = {0x1110: "global", 0x110F: "local", 0x1147: "global", 0x1146: "local"}
S_COMPILE3 = 0x113C
S_BUILDINFO = 0x114C
S_OBJNAME = 0x1101
S_THUNK32 = 0x1102
S_SEPCODE = 0x1132


def parse_proc(rec):
    """(type index, size, segment, offset, flags, name) of an S_*PROC32 record (bytes after the kind)."""
    size, typ, off, seg = u32(rec, 12), u32(rec, 24), u32(rec, 28), u16(rec, 32)
    flags = rec[34] if len(rec) > 34 else 0
    return typ, size, seg, off, flags, cstr(rec, 35)[0]


def parse_compile3(rec):
    flags = u32(rec, 0)
    fe = struct.unpack_from("<4H", rec, 6)
    be = struct.unpack_from("<4H", rec, 14)
    ver = cstr(rec, 22)[0]
    langs = {0: "C", 1: "C++", 2: "Fortran", 3: "MASM", 7: "CVTRES", 0xA: "LINK"}
    return {"language": langs.get(flags & 0xFF, flags & 0xFF), "frontend": ".".join(map(str, fe)),
            "backend": ".".join(map(str, be)), "version": ver, "ltcg": bool(flags & 0x400),
            "pgo": bool(flags & 0x40000), "machine": u16(rec, 4)}


# Type and id streams ------------------------------------------------

class TypeStream:
    """The records of the TPI (2) or IPI (4) stream, by index (from 0x1000)."""

    def __init__(self, s):
        self.s = s
        self.offsets = []
        if len(s) < 56:
            return
        hsize, first, last = u32(s, 4), u32(s, 8), u32(s, 12)
        self.first = first
        o = hsize
        for _ in range(first, last):
            if o + 4 > len(s):
                break
            ln = u16(s, o)
            self.offsets.append(o)
            o += 2 + ln

    def record(self, ti):
        k = ti - getattr(self, "first", 0x1000)
        if not 0 <= k < len(self.offsets):
            return None, b""
        o = self.offsets[k]
        ln = u16(self.s, o)
        return u16(self.s, o + 2), self.s[o + 4:o + 2 + ln]


def numeric_leaf(b, o):
    v = u16(b, o)
    if v < 0x8000:
        return v, o + 2
    sizes = {0x8000: 1, 0x8001: 2, 0x8002: 2, 0x8003: 4, 0x8004: 4, 0x8009: 8, 0x800A: 8}
    n = sizes.get(v, 0)
    return int.from_bytes(b[o + 2:o + 2 + n], "little"), o + 2 + n


SIMPLE = {0x00: "<none>", 0x03: "void", 0x08: "HRESULT", 0x10: "signed char", 0x20: "unsigned char",
          0x68: "int8_t", 0x69: "uint8_t", 0x70: "char", 0x71: "wchar_t", 0x7A: "char16_t", 0x7B: "char32_t",
          0x7C: "char8_t", 0x11: "short", 0x21: "unsigned short", 0x72: "short", 0x73: "unsigned short",
          0x12: "long", 0x22: "unsigned long", 0x74: "int", 0x75: "unsigned int", 0x13: "__int64",
          0x23: "unsigned __int64", 0x76: "__int64", 0x77: "unsigned __int64", 0x14: "__int128",
          0x24: "unsigned __int128", 0x40: "float", 0x41: "double", 0x42: "long double", 0x46: "_Float16",
          0x30: "bool", 0x31: "bool16", 0x32: "bool32", 0x33: "bool64", 0x01: "<absolute>", 0x02: "<segment>",
          0x07: "<not translated>", 0x0F: "<bit>"}
CALLCONV = {0: "__cdecl", 4: "__fastcall", 7: "__stdcall", 0xB: "__thiscall", 0x18: "__vectorcall",
            0x16: "__clrcall"}


class TypeNamer:
    """Renders type indices as C++-like text (enough for a prototype line)."""

    def __init__(self, tpi):
        self.tpi = tpi
        self.memo = {}

    def name(self, ti, depth=0):
        if ti < 0x1000:
            base = SIMPLE.get(ti & 0xFF, f"<simple {ti:#x}>")
            return base + ("*" if (ti >> 8) & 7 else "")
        if ti in self.memo:
            return self.memo[ti]
        if depth > 24:
            return "<deep>"
        kind, r = self.tpi.record(ti)
        try:
            t = self._name(kind, r, depth)
        except FormatError:
            t = f"<bad type {ti:#x}>"
        self.memo[ti] = t
        return t

    def _name(self, kind, r, depth):
        n = lambda ti: self.name(ti, depth + 1)  # noqa: E731
        if kind == 0x1001:  # LF_MODIFIER
            m = u16(r, 4)
            q = (" const" if m & 1 else "") + (" volatile" if m & 2 else "") + (" __unaligned" if m & 4 else "")
            return n(u32(r, 0)) + q
        if kind == 0x1002:  # LF_POINTER
            attr = u32(r, 4)
            mode = (attr >> 5) & 7
            suffix = {0: "*", 1: "&", 2: "::*", 3: "::*", 4: "&&"}.get(mode, "*")
            q = (" const" if attr & 0x400 else "") + (" volatile" if attr & 0x200 else "")
            return n(u32(r, 0)) + suffix + q
        if kind in (0x1504, 0x1505, 0x1519):  # class, struct, interface
            _, o = numeric_leaf(r, 16)
            return cstr(r, o)[0]
        if kind == 0x1506:  # LF_UNION
            _, o = numeric_leaf(r, 8)
            return cstr(r, o)[0]
        if kind == 0x1507:  # LF_ENUM
            return cstr(r, 12)[0]
        if kind == 0x1503:  # LF_ARRAY
            size, _ = numeric_leaf(r, 8)
            return n(u32(r, 0)) + f"[{size}]"
        if kind == 0x1008:  # LF_PROCEDURE
            return n(u32(r, 0)) + " (*)(" + self.args(u32(r, 8), depth) + ")"
        if kind == 0x1009:
            return n(u32(r, 0)) + " (" + n(u32(r, 4)) + "::*)(" + self.args(u32(r, 16), depth) + ")"
        if kind == 0x1205:  # LF_BITFIELD
            return n(u32(r, 0))
        if kind == 0x1609 or kind == 0x1608:
            return "<udt>"
        return f"<leaf {kind:#x}>"

    def args(self, ti, depth=0):
        kind, r = self.tpi.record(ti)
        if kind != 0x1201:
            return "?"
        cnt = u32(r, 0)
        parts = []
        for k in range(min(cnt, 256)):
            a = u32(r, 4 + 4 * k)
            parts.append("..." if a == 0 else self.name(a, depth + 1))
        return ", ".join(parts) if parts else "void"

    def prototype(self, ti, name):
        """`ret __conv name(args)` of an LF_PROCEDURE / LF_MFUNCTION, or None."""
        kind, r = self.tpi.record(ti)
        try:
            if kind == 0x1008:
                ret, cc, argl = u32(r, 0), r[4], u32(r, 8)
                return f"{self.name(ret)} {CALLCONV.get(cc, '')} {name}({self.args(argl)})".replace("  ", " ")
            if kind == 0x1009:
                ret, cls, this, cc, argl = u32(r, 0), u32(r, 4), u32(r, 8), r[12], u32(r, 16)
                static = " static" if this == 0 else ""
                return f"{self.name(ret)} {CALLCONV.get(cc, '')} {name}({self.args(argl)}){static}".replace("  ", " ")
        except FormatError:
            return None
        return None


def build_info(ipi, ti):
    """{cwd, tool, source, pdb, args} of an LF_BUILDINFO id (the compiler's command line)."""
    kind, r = ipi.record(ti)
    if kind != 0x1603:
        return None
    cnt = u16(r, 0)
    vals = []
    for k in range(min(cnt, 8)):
        sid = u32(r, 2 + 4 * k)
        vals.append(string_id(ipi, sid) if sid else "")
    keys = ["cwd", "tool", "source", "pdb", "args"]
    return dict(zip(keys, vals))


def string_id(ipi, ti, depth=0):
    kind, r = ipi.record(ti)
    if kind != 0x1605 or depth > 8:
        return ""
    sub = u32(r, 0)
    text = cstr(r, 4)[0]
    if sub:  # LF_SUBSTR_LIST of further string ids, then this one
        k2, r2 = ipi.record(sub)
        if k2 == 0x1604:
            n = u32(r2, 0)
            text = "".join(string_id(ipi, u32(r2, 4 + 4 * k), depth + 1) for k in range(min(n, 64))) + text
    return text


def func_id_type(ipi, ti):
    """The TPI procedure type behind an IPI LF_FUNC_ID / LF_MFUNC_ID."""
    kind, r = ipi.record(ti)
    if kind in (0x1601, 0x1602):
        return u32(r, 4)
    return None


# ---------------------------------------------------------------- functions, modules, lines

RUNTIME_LIBS = {
    # C runtime (static and the static part of the DLL import libraries)
    "libcmt": "crt", "libcmtd": "crt", "msvcrt": "crt", "msvcrtd": "crt", "libucrt": "crt", "libucrtd": "crt",
    "ucrt": "crt", "ucrtd": "crt", "libvcruntime": "crt", "libvcruntimed": "crt", "vcruntime": "crt",
    "vcruntimed": "crt", "oldnames": "crt", "legacy_stdio_definitions": "crt", "legacy_stdio_wide_specifiers": "crt",
    "chkstk": "crt",
    # C++ standard library and the concurrency runtime
    "libcpmt": "cxx", "libcpmtd": "cxx", "libcpmt1": "cxx", "msvcprt": "cxx", "msvcprtd": "cxx",
    "libconcrt": "cxx", "libconcrtd": "cxx", "concrt": "cxx", "msvcurt": "cxx", "comsuppw": "cxx",
}

# Undecorated names of the C++ standard library and of runtime helpers compiled into the
# program's own objects (template instantiations, inline functions): the name rule.
STD_PREFIXES = ("std::", "stdext::", "Concurrency::", "concurrency::", "__std_", "__crt_", "_Init_", "__acrt_",
                "__vcrt_", "__scrt_", "`std::")


def module_class(mod, third_party=(), own_libs=(), source=None):
    """The library class of a DBI module: crt, cxx, import, linker, third-party or own.

    The rule: a module whose object came from a library of the MSVC toolset or the Windows SDK
    (`VC\\Tools\\MSVC\\...\\lib`, `Windows Kits\\...\\ucrt`) is runtime code, `crt` or `cxx` by the
    library's name (RUNTIME_LIBS); an import library's or `Import:` module is `import`; `* Linker *`
    is `linker`; any other library (vcpkg, a bundled dependency) is `third-party` unless its base
    name is one of the input's `own_libs` (a library the program builds from its own source), as
    is an object whose path or source file (`source`, from its build information record) contains
    one of the input's `third_party` path fragments; the rest is `own`.
    """
    name, obj = mod["module"], mod["obj"]
    where = (name + "|" + (source or "")).lower().replace("/", "\\")
    tp = [p.lower().replace("/", "\\") for p in third_party]
    if name == "* Linker *":
        return "linker"
    if name.startswith("Import:") or name.startswith("* CIL *"):
        return "import"
    low = obj.lower().replace("/", "\\")
    if low.endswith(".lib") and obj != name:
        base = low.rsplit("\\", 1)[-1][:-4]
        if name.lower().endswith((".dll", ".exe", ".drv")):
            return "import"  # the import thunks of a DLL's import library
        if base in RUNTIME_LIBS:
            return RUNTIME_LIBS[base]
        if "\\windows kits\\" in low and "\\um\\" in low:
            return "import"
        if "\\vc\\tools\\msvc\\" in low or "\\windows kits\\" in low:
            return "crt"
        if any(base == x.lower() for x in own_libs):
            return "third-party" if any(p in where for p in tp) else "own"
        return "third-party"
    if any(p in where for p in tp):
        return "third-party"
    return "own"


class Function:
    __slots__ = ("rva", "size", "name", "publics", "module", "kind", "type", "prototype", "ptype", "file",
                 "first_line", "last_line", "line_files", "procnames")

    def __init__(self, rva, size, name, module, kind, typ=0):
        self.rva, self.size, self.name, self.module, self.kind, self.type = rva, size, name, module, kind, typ
        self.publics = []
        self.procnames = {name} if kind != "public" else set()
        self.prototype = None
        self.ptype = None  # the TPI index of the procedure type (LF_PROCEDURE / LF_MFUNCTION)
        self.file = None
        self.first_line = self.last_line = None
        self.line_files = 0


def read_functions(pdb, lines=False, prototypes=False):
    """Every function of the PDB: the modules' procedure records, then the code publics no procedure covers.

    Returns (functions sorted by rva, per-module facts). A procedure's `name` is its undecorated name
    (as the compiler wrote the record); `publics` the decorated public names at its address.
    """
    d = pdb.dbi()
    mods = d["modules"]
    names = pdb.names_buffer() if lines else b""
    ipi = TypeStream(pdb.stream(4))
    tpi = TypeStream(pdb.stream(2)) if prototypes else None
    namer = TypeNamer(tpi) if prototypes else None
    facts = []
    funcs = {}
    for mi, m in enumerate(mods):
        f = {"compile": None, "buildinfo": None, "procs": 0, "sepcode": 0}
        for kind, rec in pdb.module_symbols(m):
            try:
                if kind in S_PROCS:
                    typ, size, seg, off, flags, name = parse_proc(rec)
                    rva = pdb.rva(seg, off)
                    if rva is None:
                        continue
                    fn = Function(rva, size, name, mi, "proc-" + S_PROCS[kind], typ)
                    if prototypes:
                        t = func_id_type(ipi, typ) if kind in (0x1147, 0x1146) else typ
                        if t:
                            fn.prototype = namer.prototype(t, name)
                            fn.ptype = t
                    old = funcs.get(rva)
                    if old is None or old.size < size:
                        if old is not None:
                            fn.procnames |= old.procnames
                        funcs[rva] = fn
                    else:
                        old.procnames.add(name)
                    f["procs"] += 1
                elif kind == S_COMPILE3 and f["compile"] is None:
                    f["compile"] = parse_compile3(rec)
                elif kind == S_BUILDINFO and f["buildinfo"] is None:
                    f["buildinfo"] = build_info(ipi, u32(rec, 0))
                elif kind == S_SEPCODE:
                    f["sepcode"] += 1
            except FormatError:
                continue
        facts.append(f)
        if lines:
            try:
                _module_lines(pdb, m, names, funcs)
            except FormatError:
                pass
    # Publics: names for the procedures, and functions of their own where no procedure is
    contrib = sorted((pdb.rva(s, o), sz, mod) for s, o, sz, ch, mod in d["contributions"]
                     if ch & 0x20 and pdb.rva(s, o) is not None)
    starts = [c[0] for c in contrib]
    import bisect
    pubs = sorted(pdb.publics(), key=lambda p: p[1])
    for name, rva, is_fn in pubs:
        fn = funcs.get(rva)
        if fn is not None:
            fn.publics.append(name)
            continue
        if not is_fn:
            continue
        k = bisect.bisect_right(starts, rva) - 1
        if k < 0 or not (contrib[k][0] <= rva < contrib[k][0] + contrib[k][1]):
            continue
        fn = Function(rva, 0, name, contrib[k][2], "public")
        fn.publics.append(name)
        funcs[rva] = fn
    out = sorted(funcs.values(), key=lambda f: f.rva)
    # Sizes of public-only functions: to the next function or the end of the contribution
    for i, fn in enumerate(out):
        if fn.size == 0:
            k = bisect.bisect_right(starts, fn.rva) - 1
            end = contrib[k][0] + contrib[k][1]
            if i + 1 < len(out):
                end = min(end, out[i + 1].rva)
            fn.size = max(0, end - fn.rva)
    return out, facts


def _module_lines(pdb, m, names, funcs):
    c13 = pdb.module_c13(m)
    o = 0
    chk = {}
    blocks = []
    while o + 8 <= len(c13):
        typ, ln = u32(c13, o), u32(c13, o + 4)
        body = c13[o + 8:o + 8 + ln]
        if typ == 0xF4:  # DEBUG_S_FILECHKSMS
            p = 0
            while p + 6 <= len(body):
                name_off, cb = u32(body, p), body[p + 4]
                chk[p] = cstr(names, name_off)[0] if name_off < len(names) else "?"
                p = (p + 6 + cb + 3) & ~3
        elif typ == 0xF2:  # DEBUG_S_LINES
            blocks.append(body)
        o += 8 + ((ln + 3) & ~3)
    for body in blocks:
        off, seg, flags = u32(body, 0), u16(body, 4), u16(body, 6)
        rva = pdb.rva(seg, off)
        fn = funcs.get(rva)
        if fn is None:
            continue
        p = 12
        files = set()
        while p + 12 <= len(body):
            fid, n, cb = u32(body, p), u32(body, p + 4), u32(body, p + 8)
            file = chk.get(fid, "?")
            for k in range(n):
                line = u32(body, p + 12 + 8 * k + 4) & 0xFFFFFF
                if line in (0, 0xFEEFEE, 0xF00F00):
                    continue
                if fn.file is None:
                    fn.file = file
                if file == fn.file:
                    fn.first_line = line if fn.first_line is None else min(fn.first_line, line)
                    fn.last_line = line if fn.last_line is None else max(fn.last_line, line)
            files.add(file)
            p += max(cb, 12)
        fn.line_files = len(files)


def line_table(pdb, m, names):
    """(rva, file, line) of every line record of one module, by address."""
    c13 = pdb.module_c13(m)
    o = 0
    chk = {}
    out = []
    blocks = []
    while o + 8 <= len(c13):
        typ, ln = u32(c13, o), u32(c13, o + 4)
        body = c13[o + 8:o + 8 + ln]
        if typ == 0xF4:
            p = 0
            while p + 6 <= len(body):
                name_off, cb = u32(body, p), body[p + 4]
                chk[p] = cstr(names, name_off)[0] if name_off < len(names) else "?"
                p = (p + 6 + cb + 3) & ~3
        elif typ == 0xF2:
            blocks.append(body)
        o += 8 + ((ln + 3) & ~3)
    for body in blocks:
        off, seg = u32(body, 0), u16(body, 4)
        base = pdb.rva(seg, off)
        if base is None:
            continue
        p = 12
        while p + 12 <= len(body):
            fid, n, cb = u32(body, p), u32(body, p + 4), u32(body, p + 8)
            file = chk.get(fid, "?")
            for k in range(n):
                delta = u32(body, p + 12 + 8 * k)
                line = u32(body, p + 12 + 8 * k + 4) & 0xFFFFFF
                out.append((base + delta, file, line))
            p += max(cb, 12)
    return out


def vftables(pdb):
    r"""{rva: class name} of every vftable the PDB names: the data symbols `X::\`vftable'` (global
    ones in the symbol record stream, internal ones in the modules' streams; a secondary table is
    `X::\`vftable'{for \`B'}`), and the `??_7X@@6B...` publics."""
    out = {}

    def add(name, seg, off):
        rva = pdb.rva(seg, off)
        if rva is None:
            return
        if name.startswith("??_7"):
            scope = name[4:].split("@@6B", 1)[0]
            # `Name@Ns1@Ns2` is `Ns2::Ns1::Name` (a template, `?$`, is left decorated)
            out.setdefault(rva, scope if "?" in scope else "::".join(reversed(scope.split("@"))))
        elif "::`vftable'" in name:
            out[rva] = name.split("::`vftable'", 1)[0]

    d = pdb.dbi()
    s = pdb.stream(d["symrec_stream"])
    o = 0
    while o + 4 <= len(s):
        ln, kind = u16(s, o), u16(s, o + 2)
        if ln < 2:
            break
        if kind in (0x110C, 0x110D):  # S_LDATA32, S_GDATA32: type, offset, segment, name
            add(cstr(s, o + 14)[0], u16(s, o + 12), u32(s, o + 8))
        elif kind == 0x110E:
            add(cstr(s, o + 14)[0], u16(s, o + 12), u32(s, o + 8))
        o += 2 + ln
    for m in d["modules"]:
        for kind, rec in pdb.module_symbols(m):
            if kind in (0x110C, 0x110D):
                try:
                    add(cstr(rec, 10)[0], u16(rec, 8), u32(rec, 4))
                except FormatError:
                    pass
    return out


def link_command(pdb):
    """The linker's command line (S_ENVBLOCK `cmd` of the `* Linker *` module), or None."""
    for m in pdb.dbi()["modules"]:
        if m["module"] != "* Linker *":
            continue
        for kind, rec in pdb.module_symbols(m):
            if kind == 0x113D:
                parts = rec[1:].split(b"\0")
                kv = dict(zip(parts[0::2], parts[1::2]))
                return kv.get(b"cmd", b"").decode("utf-8", "replace")
    return None


def is_std_name(name):
    return name.startswith(STD_PREFIXES)


# ---------------------------------------------------------------- types: sizes, members, prototypes

SIMPLE_SIZE = {0x03: 0, 0x08: 4, 0x10: 1, 0x20: 1, 0x68: 1, 0x69: 1, 0x70: 1, 0x71: 2, 0x7A: 2, 0x7B: 4, 0x7C: 1,
               0x11: 2, 0x21: 2, 0x72: 2, 0x73: 2, 0x12: 4, 0x22: 4, 0x74: 4, 0x75: 4, 0x13: 8, 0x23: 8, 0x76: 8,
               0x77: 8, 0x14: 16, 0x24: 16, 0x78: 16, 0x79: 16, 0x40: 4, 0x41: 8, 0x42: 10, 0x46: 2, 0x30: 1,
               0x31: 2, 0x32: 4, 0x33: 8}
UDT_KINDS = (0x1504, 0x1505, 0x1506, 0x1519)  # class, struct, union, interface


class TypeInfo:
    """Sizes, member lists and prototypes from the TPI stream (the CodeView leaf records).

    Forward references of classes are resolved to their definition by unique name, else by name.
    `members(ti)` gives a UDT's direct data: base classes, data members and the vftable pointer;
    `leaves(ti)` flattens them (bases and members of class type expanded, arrays expanded up to
    a bound) into scalar members at byte offsets. `proto(ti)` describes a procedure type for the
    calling convention of x64: the parameter positions a caller fills (`this` and a hidden
    result pointer included).
    """

    def __init__(self, tpi):
        self.tpi = tpi
        self.namer = TypeNamer(tpi)
        self.by_unique, self.by_name = {}, {}
        for k in range(len(tpi.offsets)):
            ti = tpi.first + k
            kind, r = tpi.record(ti)
            if kind not in UDT_KINDS + (0x1507,):
                continue
            try:
                prop, name, unique = self._udt_head(kind, r)
            except FormatError:
                continue
            if prop & 0x80:
                continue
            if unique:
                self.by_unique.setdefault(unique, ti)
            self.by_name.setdefault(name, ti)
        self._size = {}
        self._members = {}

    @staticmethod
    def _udt_head(kind, r):
        """(property, name, unique name or None) of a class, union or enum record."""
        prop = u16(r, 2)
        if kind == 0x1507:
            o = 12
        elif kind == 0x1506:
            _, o = numeric_leaf(r, 8)
        else:
            _, o = numeric_leaf(r, 16)
        name, o = cstr(r, o)
        unique = cstr(r, o)[0] if prop & 0x200 and o < len(r) else None
        return prop, name, unique

    def resolve(self, ti):
        """The definition of a forward-referenced class, union or enum (or ti itself)."""
        if ti < 0x1000:
            return ti
        kind, r = self.tpi.record(ti)
        if kind in UDT_KINDS + (0x1507,):
            try:
                prop, name, unique = self._udt_head(kind, r)
            except FormatError:
                return ti
            if prop & 0x80:
                return self.by_unique.get(unique) or self.by_name.get(name) or ti
        return ti

    def strip(self, ti):
        """ti without its modifiers (const, volatile)."""
        for _ in range(16):
            if ti < 0x1000:
                return ti
            kind, r = self.tpi.record(ti)
            if kind != 0x1001:
                return ti
            ti = u32(r, 0)
        return ti

    def kind(self, ti):
        ti = self.resolve(self.strip(ti))
        if ti < 0x1000:
            return "pointer" if (ti >> 8) & 7 else "simple"
        k, _ = self.tpi.record(ti)
        return {0x1002: "pointer", 0x1503: "array", 0x1507: "enum", 0x1205: "bitfield", 0x1504: "class",
                0x1505: "class", 0x1519: "class", 0x1506: "union", 0x1008: "procedure",
                0x1009: "procedure"}.get(k, "other")

    def name(self, ti):
        return self.namer.name(ti)

    def size(self, ti, depth=0):
        ti = self.resolve(self.strip(ti))
        if ti < 0x1000:
            return 8 if (ti >> 8) & 7 else SIMPLE_SIZE.get(ti & 0xFF, 0)
        if ti in self._size:
            return self._size[ti]
        if depth > 32:
            return 0
        kind, r = self.tpi.record(ti)
        n = 0
        try:
            if kind == 0x1002:
                n = (u32(r, 4) >> 13) & 0x3F
            elif kind in (0x1504, 0x1505, 0x1519):
                n = numeric_leaf(r, 16)[0]
            elif kind == 0x1506:
                n = numeric_leaf(r, 8)[0]
            elif kind == 0x1503:
                n = numeric_leaf(r, 8)[0]
            elif kind == 0x1507:
                n = self.size(u32(r, 4), depth + 1)
            elif kind == 0x1205:
                n = self.size(u32(r, 0), depth + 1)
        except FormatError:
            n = 0
        self._size[ti] = n
        return n

    def udt(self, ti):
        """{name, size, vshape slots, has_vfptr, ctor, opassign, bases} of a class, or None."""
        ti = self.resolve(self.strip(ti))
        if ti < 0x1000:
            return None
        kind, r = self.tpi.record(ti)
        if kind not in UDT_KINDS:
            return None
        prop, name, _ = self._udt_head(kind, r)
        slots = 0
        if kind != 0x1506:
            vshape = u32(r, 12)
            vk, vr = self.tpi.record(vshape) if vshape else (None, b"")
            if vk == 0x000A:
                slots = u16(vr, 0)
        mem = self.members(ti)
        return {"ti": ti, "name": name, "size": self.size(ti), "slots": slots, "union": kind == 0x1506,
                "ctor": bool(prop & 0x2), "opassign": bool(prop & 0x20),
                "bases": [m for m in mem if m[3] == "base"], "vfptr": any(m[3] == "vfptr" for m in mem)}

    def members(self, ti):
        """[(offset, type index, name, kind)] of a UDT's direct data: kind base, vbase (virtual
        base: offset unknown, -1), member, vfptr. Static members, methods and nested types are not
        data."""
        ti = self.resolve(self.strip(ti))
        if ti in self._members:
            return self._members[ti]
        out = []
        kind, r = self.tpi.record(ti)
        if kind in UDT_KINDS:
            field = u32(r, 4)
            seen = set()
            while field and field not in seen:
                seen.add(field)
                field = self._fieldlist(field, out)
        self._members[ti] = out
        return out

    def _fieldlist(self, ti, out):
        """Appends the data of one LF_FIELDLIST to out; returns the continuation (LF_INDEX) or 0."""
        kind, r = self.tpi.record(ti)
        if kind != 0x1203:
            return 0
        o, nxt = 0, 0
        try:
            while o + 2 <= len(r):
                leaf = u16(r, o)
                if r[o] >= 0xF0:  # LF_PAD1..15: skip to the next subrecord
                    o += max(1, r[o] & 0x0F)
                    continue
                if leaf == 0x1400:  # LF_BCLASS
                    t = u32(r, o + 4)
                    off, o = numeric_leaf(r, o + 8)
                    out.append((off, t, "", "base"))
                elif leaf in (0x1401, 0x1402):  # LF_VBCLASS, LF_IVBCLASS
                    t = u32(r, o + 4)
                    _, o2 = numeric_leaf(r, o + 12)
                    _, o = numeric_leaf(r, o2)
                    out.append((-1, t, "", "vbase"))
                elif leaf == 0x150D:  # LF_MEMBER
                    t = u32(r, o + 4)
                    off, o2 = numeric_leaf(r, o + 8)
                    name, o = cstr(r, o2)
                    out.append((off, t, name, "member"))
                elif leaf == 0x150E:  # LF_STMEMBER
                    _, o = cstr(r, o + 8)
                elif leaf == 0x150F:  # LF_METHOD
                    _, o = cstr(r, o + 8)
                elif leaf == 0x1511:  # LF_ONEMETHOD
                    attr = u16(r, o + 2)
                    p = o + 8 + (4 if ((attr >> 2) & 7) in (4, 6) else 0)
                    _, o = cstr(r, p)
                elif leaf == 0x1510:  # LF_NESTTYPE
                    _, o = cstr(r, o + 8)
                elif leaf == 0x1409:  # LF_VFUNCTAB
                    out.append((0, u32(r, o + 4), "__vfptr", "vfptr"))
                    o += 8
                elif leaf == 0x1404:  # LF_INDEX
                    nxt = u32(r, o + 4)
                    o += 8
                elif leaf == 0x1502:  # LF_ENUMERATE
                    _, o2 = numeric_leaf(r, o + 4)
                    _, o = cstr(r, o2)
                elif leaf == 0x140B:  # LF_FRIENDCLS
                    o += 8
                elif leaf in (0x150C, 0x1512):  # LF_FRIENDFCN, LF_NESTTYPEEX
                    _, o = cstr(r, o + 8)
                elif leaf == 0x140C:  # LF_VFUNCOFF
                    o += 12
                else:
                    break  # an unknown leaf: the rest of this list cannot be walked
        except FormatError:
            pass
        return nxt

    def leaves(self, ti, base=0, depth=0, limit=4096):
        """[(offset, size, path, kind)] of the scalar data of a UDT at byte offsets: bases and
        members of class type expanded, arrays expanded to at most 64 elements, bit fields as
        their storage unit (once per unit); kind is member or vfptr."""
        out = []
        self._leaves(ti, base, depth, "", out, limit)
        out.sort()
        dedup = []
        for x in out:
            if not dedup or dedup[-1][:2] != x[:2]:
                dedup.append(x)
        return dedup

    def _leaves(self, ti, base, depth, path, out, limit):
        if depth > 12 or len(out) >= limit:
            return
        for off, t, name, kind in self.members(ti):
            if kind == "vbase" or off < 0:
                continue
            if kind == "vfptr":
                out.append((base + off, 8, path + "__vfptr", "vfptr"))
                continue
            self._place(t, base + off, depth, path + (name or self.name(t)), out, limit)

    def _place(self, t, at, depth, path, out, limit):
        k = self.kind(t)
        if k in ("class", "union"):
            if k == "union":
                for off, t2, name, _ in self.members(t):
                    self._place(t2, at + off, depth + 1, path + "." + name, out, limit)
            else:
                self._leaves(t, at, depth + 1, path + ".", out, limit)
        elif k == "array":
            tt = self.resolve(self.strip(t))
            _, r = self.tpi.record(tt)
            elem = u32(r, 0)
            es = self.size(elem)
            n = self.size(tt) // es if es else 0
            for i in range(min(n, 64)):
                self._place(elem, at + i * es, depth + 1, f"{path}[{i}]", out, limit)
        elif k != "procedure":
            sz = self.size(t)
            if sz:
                out.append((at, sz, path, "member"))

    def proto(self, ti):
        """A procedure type: {ret, args, variadic, cls (class name of a member function or None),
        static, ctor, hidden_ret, positions} where positions is the number of argument positions
        on x64 (`this`, then a hidden result pointer when the result is a UDT returned through
        memory, then the parameters, `...` not counted). The hidden result: a non-static member
        function returns every UDT through memory; other functions every UDT that is not 1, 2, 4
        or 8 bytes, or has constructors, an assignment operator, base classes or a vftable
        pointer (C++03 non-POD: MSVC's rule, approximated by the record's properties)."""
        kind, r = self.tpi.record(ti)
        if kind == 0x1008:
            ret, attr, argl = u32(r, 0), r[5], u32(r, 8)
            cls, this = None, 0
        elif kind == 0x1009:
            ret, cls_ti, this, attr, argl = u32(r, 0), u32(r, 4), u32(r, 8), r[13], u32(r, 16)
            cls = self.name(cls_ti)
        else:
            return None
        ak, ar = self.tpi.record(argl)
        args = [u32(ar, 4 + 4 * k) for k in range(min(u32(ar, 0), 256))] if ak == 0x1201 else []
        variadic = bool(args) and args[-1] == 0
        if variadic:
            args = args[:-1]
        static = kind == 0x1009 and this == 0
        member = kind == 0x1009 and not static
        hidden = False
        rk = self.kind(ret)
        if rk in ("class", "union"):
            u = self.udt(ret)
            size = u["size"] if u else 0
            hidden = member or bool(attr & 1) or size not in (1, 2, 4, 8) or (
                u is not None and (u["ctor"] or u["opassign"] or u["bases"] or u["vfptr"]))
        return {"ret": ret, "ret_void": self.strip(ret) == 0x03, "args": args, "variadic": variadic, "cls": cls,
                "static": static, "member": member, "ctor": bool(attr & 2), "hidden_ret": hidden,
                "positions": len(args) + (1 if member else 0) + (1 if hidden else 0)}


# ---------------------------------------------------------------- CLI

def pdb_facts(pdb):
    d = pdb.dbi()
    libs = {}
    for m in d["modules"]:
        libs[m["obj"]] = libs.get(m["obj"], 0) + 1
    return {"identity": pdb.identity(), "dbi_build": d["build"], "modules": len(d["modules"]),
            "omap": d["omap"], "contributions": len(d["contributions"]),
            "libraries": dict(sorted(libs.items(), key=lambda kv: -kv[1])[:40])}


def match(pe, pdb):
    cv = pe.codeview()
    if cv is None:
        return False, "the image has no CodeView record"
    # The age the linker writes into both the CodeView record and the DBI stream; the information
    # stream's age grows when a tool rewrites the PDB (Microsoft's symbol server PDBs: 7 for 1).
    dbi_age = pdb.dbi()["age"]
    ok = cv[0] == pdb.guid and (cv[1] == pdb.age or cv[1] == dbi_age)
    why = (f"image {guid_text(cv[0])} age {cv[1]}, pdb {guid_text(pdb.guid)} age {pdb.age} "
           f"(DBI age {dbi_age})")
    return ok, why


def main(argv):
    if len(argv) >= 2 and argv[0] == "pe":
        print(json.dumps(PE(open(argv[1], "rb").read()).facts(), indent=1))
    elif len(argv) >= 2 and argv[0] == "pdb":
        print(json.dumps(pdb_facts(PDB(open(argv[1], "rb").read())), indent=1))
    elif len(argv) >= 3 and argv[0] == "match":
        ok, why = match(PE(open(argv[1], "rb").read()), PDB(open(argv[2], "rb").read()))
        print(("match: " if ok else "MISMATCH: ") + why)
        return 0 if ok else 1
    else:
        print(__doc__, file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
