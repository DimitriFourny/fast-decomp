#!/usr/bin/env python3
"""Download the MSVC inputs of the corpus with their PDBs and sources (docs/CONTRIBUTING.md).

usage: fetch_msvc.py [--only NAME[,NAME...]] [--no-source] [--list] [OUT]

OUT defaults to $FD_CORPUS. For every input below the script writes

  OUT/msvc/NAME/       the executables and their PDBs, a README (origin, version, tag, commit,
                       licence, toolset, SHA-256 of each file) and input.json (the same, for scripts)
  OUT/src-msvc/NAME/   the source at the release's tag (shallow clone, submodules included; the
                       .git directories removed when they exceed 100 MB)

Each file is downloaded from the project's official release (zip members are read through HTTP
range requests: only the central directory and the member's own bytes are fetched), checked
against its SHA-256 and, for a PDB, against the executable's CodeView record (GUID and age);
the clone is checked against the tag's commit. Files already present with the right SHA-256 and a
source directory already at the commit are left alone: running the script again does nothing.
Nothing downloaded is executed.

Needs python3 and git; for the 7z archive (GZDoom's PDB), `7z` (p7zip) on the PATH or the Python
module py7zr. Network: github.com, cdn.openttd.org, symbols.openttd.org, files.sumatrapdfreader.org.
"""
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import urllib.request
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import msvcpe  # noqa: E402

GH = "https://github.com"

# Each file: (name in OUT/msvc/NAME, SHA-256, how to get it). Ways: ("url", URL), ("zip", URL,
# member), ("7z", URL, archive SHA-256, member). `pdbs` pairs a PDB with its executable.
INPUTS = [
    {
        "name": "openttd-14.1",
        "what": "OpenTTD 14.1, the transport simulation game: the official Windows 64-bit release",
        "version": "14.1", "licence": "GPL-2.0-only",
        "files": [
            ("openttd.exe", "d8ef27fb59b57a4a0de4829d7a985b44e879679d886ee804acded9b95fd23434",
             ("zip", "https://cdn.openttd.org/openttd-releases/14.1/openttd-14.1-windows-win64.zip",
              "openttd-14.1-windows-win64/openttd.exe")),
            ("openttd.pdb", "b8b1c6d1385e4f04932df10389ee58e739a1de6ad25e2aea636350aa33ed2dfd",
             ("url", "https://symbols.openttd.org/openttd.pdb/8D2E8E50715B4CD590135D99E9EB71091/openttd.pdb")),
        ],
        "pdbs": {"openttd.pdb": "openttd.exe"},
        "source": ("https://github.com/OpenTTD/OpenTTD.git", "14.1", "61342620bc4c0971b28b3578379b53d04d2f11f1"),
        "pdb_truth": {"third_party": ["\\3rdparty\\"], "own_libs": []},
        "notes": "The PDB is not part of the release archive: OpenTTD's release workflow uploads it to its "
                 "symbol server (symbols.openttd.org), filed under the GUID and age of the executable.",
    },
    {
        "name": "openrct2-0.5.7",
        "what": "OpenRCT2 0.5.7, the RollerCoaster Tycoon 2 re-implementation: the official Windows x64 release",
        "version": "0.5.7", "licence": "GPL-3.0-or-later",
        "files": [
            ("openrct2.exe", "b3499bdbd02efa3a317d053ef077c431460672412b93152c2a1b6ce6294a853a",
             ("zip", f"{GH}/OpenRCT2/OpenRCT2/releases/download/v0.5.7/OpenRCT2-v0.5.7-windows-symbols-x64.zip",
              "openrct2.exe")),
            ("openrct2-win.pdb", "7fd90a461bdf322684013df8c228535b13218356fb8e73c99321484c3d6998c0",
             ("zip", f"{GH}/OpenRCT2/OpenRCT2/releases/download/v0.5.7/OpenRCT2-v0.5.7-windows-symbols-x64.zip",
              "openrct2-win.pdb")),
        ],
        "pdbs": {"openrct2-win.pdb": "openrct2.exe"},
        "source": ("https://github.com/OpenRCT2/OpenRCT2.git", "v0.5.7", "44472e4ff821fa15711624b7fceb87cb9260c8d6"),
        "pdb_truth": {"third_party": ["\\thirdparty\\"], "own_libs": ["libopenrct2", "libopenrct2ui"]},
        "notes": "The symbols archive holds the executable of the portable release (byte-identical to the "
                 "portable zip's openrct2.exe) with its PDB; openrct2.com in it is the same program as a "
                 "console executable.",
    },
    {
        "name": "gzdoom-4.7.1",
        "what": "GZDoom 4.7.1, the Doom engine source port: the official Windows 64-bit release",
        "version": "4.7.1", "licence": "GPL-3.0-or-later",
        "files": [
            ("gzdoom.exe", "da5d7958f3a320fe5c33d18c324e80b56ed0c69c7cb237108c45916f986a4a85",
             ("zip", f"{GH}/ZDoom/gzdoom/releases/download/g4.7.1/gzdoom-4-7-1-Windows-64bit.zip", "gzdoom.exe")),
            ("gzdoomrd.pdb", "780f03851083ffe567598ff7d6ab88ab0b5f6f9ea44937a9e213335370acc02c",
             ("7z", f"{GH}/ZDoom/gzdoom/releases/download/g4.7.1/gzdoom-pdb-64bit.7z",
              "657fe70e5c74c531e6b01729cdc705a773e0c45a23ce284fcec7508b562fff97", "gzdoomrd.pdb")),
        ],
        "pdbs": {"gzdoomrd.pdb": "gzdoom.exe"},
        "source": ("https://github.com/ZDoom/gzdoom.git", "g4.7.1", "107ff702423686414680d6458fea63a2647692c4"),
        "pdb_truth": {"third_party": ["\\libraries\\", "\\thirdparty\\"], "own_libs": []},
        "notes": "Built by the maintainer with Visual Studio 2019 (RelWithDebInfo, the PDB path is "
                 "C:\\Programming\\Doom-Dev\\64bit\\gzdoomrd.pdb).",
    },
    {
        "name": "sumatrapdf-3.6.1",
        "what": "SumatraPDF 3.6.1, the document reader: the official 64-bit release (RTTI off, /GR-)",
        "version": "3.6.1", "licence": "GPL-3.0-only (bundled libraries under their own licences)",
        "files": [
            ("SumatraPDF-3.6.1-64.exe", "719f689b34f47be8ca105ce8484948474dafde0e106bab599e4a89326070c3d0",
             ("zip", "https://files.sumatrapdfreader.org/software/sumatrapdf/rel/3.6.1/SumatraPDF-3.6.1-64.zip",
              "SumatraPDF-3.6.1-64.exe")),
            ("SumatraPDF.pdb", "3b3f6290189868a79067964d70b33699869778833656c48b039e4d47815ecf41",
             ("zip", "https://files.sumatrapdfreader.org/software/sumatrapdf/rel/3.6.1/SumatraPDF-3.6.1-64.pdb.zip",
              "SumatraPDF.pdb")),
        ],
        "pdbs": {"SumatraPDF.pdb": "SumatraPDF-3.6.1-64.exe"},
        "source": ("https://github.com/sumatrapdfreader/sumatrapdf.git", "3.6.1rel",
                   "16c59fde8b824ab54c56f23aef910a6fdd874ad0"),
        "pdb_truth": {"third_party": ["\\ext\\", "\\mupdf\\"], "own_libs": ["utils"]},
        "notes": "The release page links the PDB archive next to the executable "
                 "(www.sumatrapdfreader.org/dl/rel/3.6.1/, redirected to files.sumatrapdfreader.org).",
    },
    {
        "name": "obs-studio-33.0.3",
        "what": "OBS Studio 33.0.3: the official Windows x64 release; obs64.exe (the Qt user interface, "
                "C++ runtime in DLLs, /MD) and obs-browser-page.exe (the browser source's CEF "
                "subprocess, static runtime, 0.8 MB)",
        "version": "33.0.3", "licence": "GPL-2.0-or-later",
        "files": [
            ("obs64.exe", "800924d5a9300ff6f0de227cd870bbac86790af5e93899d6740928e2013a359b",
             ("zip", f"{GH}/obsproject/obs-studio/releases/download/33.0.3/OBS-Studio-33.0.3-Windows-x64.zip",
              "bin/64bit/obs64.exe")),
            ("obs64.pdb", "09221edddef6237a0ed57bc189e070f112fd533476e8ac1dbea8f4b08713afef",
             ("zip", f"{GH}/obsproject/obs-studio/releases/download/33.0.3/OBS-Studio-33.0.3-Windows-x64-PDBs.zip",
              "bin/64bit/obs64.pdb")),
            ("obs-browser-page.exe", "84d17ae7eae51830f494f7e32ed145717f0651e6992c85f78058d580893bfeaf",
             ("zip", f"{GH}/obsproject/obs-studio/releases/download/33.0.3/OBS-Studio-33.0.3-Windows-x64.zip",
              "core/obs-browser/obs-browser-page.exe")),
            ("obs-browser-page.pdb", "21d8040aeed8a125d852ae6505f93269c94011a1fac7d9cd31b52a5668816f03",
             ("zip", f"{GH}/obsproject/obs-studio/releases/download/33.0.3/OBS-Studio-33.0.3-Windows-x64-PDBs.zip",
              "core/obs-browser/obs-browser-page.pdb")),
        ],
        "pdbs": {"obs64.pdb": "obs64.exe", "obs-browser-page.pdb": "obs-browser-page.exe"},
        "source": ("https://github.com/obsproject/obs-studio.git", "33.0.3", "f2aa9ce69caa7239ef26660b5889de4f53d9880e"),
        "pdb_truth": {"third_party": ["\\deps\\", "\\json11\\"], "own_libs": ["idian"]},
        "notes": "The release has no Rich record (the linker's version information is switched off); the PDB's "
                 "S_COMPILE3 records show cl.exe and link.exe. obs-browser-page.exe comes from the "
                 "plugins/obs-browser submodule; most of its code is CEF's libcef_dll_wrapper (third-party).",
    },
]


def log(msg):
    print(f"fetch_msvc: {msg}", file=sys.stderr, flush=True)


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def request(url, start=None, end=None):
    headers = {"User-Agent": "fast-decomp-corpus-fetch"}
    if start is not None:
        headers["Range"] = f"bytes={start}-{end}"
    return urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=300)


def download(url, dst):
    with request(url) as r, open(dst, "wb") as f:
        shutil.copyfileobj(r, f, 1 << 20)


def ranged(url, start, end):
    with request(url, start, end) as r:
        if r.status != 206:
            raise RuntimeError(f"{url}: the server ignored the range request (status {r.status})")
        total = int(r.headers["Content-Range"].split("/")[-1])
        return r.read(), total


def zip_member(url, member, dst):
    """Extracts one member of a remote zip by range requests: the end records, the central
    directory, then the member's local header and data; checks its CRC-32 and size."""
    _, total = ranged(url, 0, 0)
    tail, _ = ranged(url, max(0, total - 70000), total - 1)
    e = tail.rfind(b"PK\x05\x06")
    if e < 0:
        raise RuntimeError(f"{url}: no end of central directory")
    count = struct.unpack_from("<H", tail, e + 10)[0]
    cd_size, cd_off = struct.unpack_from("<II", tail, e + 12)
    if cd_off == 0xFFFFFFFF or count == 0xFFFF:
        z = tail.rfind(b"PK\x06\x06")
        count, cd_size, cd_off = struct.unpack_from("<QQQ", tail, z + 32)
    cd, _ = ranged(url, cd_off, cd_off + cd_size - 1)
    o = 0
    for _ in range(count):
        if cd[o:o + 4] != b"PK\x01\x02":
            break
        method = struct.unpack_from("<H", cd, o + 10)[0]
        crc, csize, usize, nl, xl, cl = struct.unpack_from("<IIIHHH", cd, o + 16)
        lho = struct.unpack_from("<I", cd, o + 42)[0]
        name = cd[o + 46:o + 46 + nl].decode("utf-8", "replace")
        extra = cd[o + 46 + nl:o + 46 + nl + xl]
        if name == member:
            if 0xFFFFFFFF in (usize, csize, lho):  # zip64 extra field: the values that overflowed, in order
                p = 0
                while p + 4 <= len(extra):
                    tag, ln = struct.unpack_from("<HH", extra, p)
                    if tag == 1:
                        vals = list(struct.unpack_from("<" + "Q" * (ln // 8), extra, p + 4))
                        if usize == 0xFFFFFFFF:
                            usize = vals.pop(0)
                        if csize == 0xFFFFFFFF:
                            csize = vals.pop(0)
                        if lho == 0xFFFFFFFF:
                            lho = vals.pop(0)
                    p += 4 + ln
            if method not in (0, 8):
                raise RuntimeError(f"{url}: {member}: compression method {method} not supported")
            lh, _ = ranged(url, lho, lho + 29)
            if lh[:4] != b"PK\x03\x04":
                raise RuntimeError(f"{url}: {member}: no local header")
            nl2, xl2 = struct.unpack_from("<HH", lh, 26)
            start = lho + 30 + nl2 + xl2
            data, _ = ranged(url, start, start + csize - 1)
            raw = zlib.decompress(data, -15) if method == 8 else data
            if len(raw) != usize or zlib.crc32(raw) != crc:
                raise RuntimeError(f"{url}: {member}: CRC or size mismatch")
            with open(dst, "wb") as f:
                f.write(raw)
            return
        o += 46 + nl + xl + cl
    raise RuntimeError(f"{url}: no member {member}")


def sevenzip_member(url, archive_sha, member, dst, tmp):
    arc = os.path.join(tmp, "archive.7z")
    download(url, arc)
    got = sha256(arc)
    if got != archive_sha:
        raise RuntimeError(f"{url}: SHA-256 {got}, expected {archive_sha}")
    out = os.path.join(tmp, "x")
    os.makedirs(out)
    if shutil.which("7z"):
        listing = subprocess.run(["7z", "l", "-slt", arc], capture_output=True, text=True, check=True).stdout
        names = [ln[7:] for ln in listing.splitlines() if ln.startswith("Path = ")][1:]
        if member not in names:
            raise RuntimeError(f"{url}: no member {member} ({names[:5]})")
        subprocess.run(["7z", "x", "-y", f"-o{out}", arc, member], check=True, capture_output=True)
    else:
        try:
            import py7zr
        except ImportError:
            raise RuntimeError("a 7z archive needs `7z` on the PATH or the Python module py7zr")
        with py7zr.SevenZipFile(arc) as z:
            names = z.getnames()
            if member not in names:
                raise RuntimeError(f"{url}: no member {member} ({names[:5]})")
            z.extract(path=out, targets=[member])
    shutil.move(os.path.join(out, member), dst)


def fetch_file(dirpath, fname, digest, how):
    dst = os.path.join(dirpath, fname)
    if os.path.exists(dst) and sha256(dst) == digest:
        log(f"{fname}: present")
        return
    with tempfile.TemporaryDirectory(dir=dirpath, prefix=".download-") as tmp:
        part = os.path.join(tmp, fname)
        if how[0] == "url":
            log(f"{fname}: {how[1]}")
            download(how[1], part)
        elif how[0] == "zip":
            log(f"{fname}: {how[2]} from {how[1]}")
            zip_member(how[1], how[2], part)
        elif how[0] == "7z":
            log(f"{fname}: {how[3]} from {how[1]}")
            sevenzip_member(how[1], how[2], how[3], part, tmp)
        else:
            raise RuntimeError(f"unknown way {how[0]}")
        got = sha256(part)
        if got != digest:
            raise RuntimeError(f"{fname}: SHA-256 {got}, expected {digest}")
        os.replace(part, dst)


def du(path):
    total = 0
    for root, _, files in os.walk(path):
        for f in files:
            p = os.path.join(root, f)
            if not os.path.islink(p):
                total += os.path.getsize(p)
    return total


def fetch_source(src_root, inp):
    url, tag, commit = inp["source"]
    dst = os.path.join(src_root, inp["name"])
    stamp = os.path.join(src_root, f".{inp['name']}.commit")
    if os.path.isdir(dst) and os.path.exists(stamp) and open(stamp).read().strip() == commit:
        log(f"{inp['name']}: source present at {commit[:12]}")
        return
    if os.path.exists(dst):
        shutil.rmtree(dst)
    log(f"{inp['name']}: cloning {url} at {tag}")
    subprocess.run(["git", "-c", "advice.detachedHead=false", "clone", "-q", "--depth", "1", "--branch", tag,
                    "--recurse-submodules", "--shallow-submodules", url, dst], check=True)
    head = subprocess.run(["git", "-C", dst, "rev-parse", "HEAD"], capture_output=True, text=True,
                          check=True).stdout.strip()
    if head != commit:
        raise RuntimeError(f"{inp['name']}: tag {tag} is at {head}, expected {commit}")
    gits = [os.path.join(r, ".git") for r, dirs, files in os.walk(dst) if ".git" in dirs or ".git" in files]
    if sum(du(g) if os.path.isdir(g) else 0 for g in gits) > 100 << 20:
        for g in gits:
            shutil.rmtree(g) if os.path.isdir(g) else os.remove(g)
        log(f"{inp['name']}: .git removed (over 100 MB)")
    with open(stamp, "w") as f:
        f.write(commit + "\n")


def describe(dirpath, inp):
    """Checks every PDB against its executable and writes README and input.json."""
    facts = {}
    for pdbname, exe in inp["pdbs"].items():
        pe = msvcpe.PE(open(os.path.join(dirpath, exe), "rb").read())
        pdb = msvcpe.PDB(open(os.path.join(dirpath, pdbname), "rb").read())
        ok, why = msvcpe.match(pe, pdb)
        if not ok:
            raise RuntimeError(f"{pdbname} does not match {exe}: {why}")
        _, mods = msvcpe.read_functions(pdb)
        own = {}
        for m, f in zip(pdb.dbi()["modules"], mods):
            c = f["compile"]
            if c and c["version"].startswith("Microsoft (R) Optimizing") and \
                    msvcpe.module_class(m, inp["pdb_truth"]["third_party"], inp["pdb_truth"]["own_libs"],
                                        (f["buildinfo"] or {}).get("source")) == "own":
                own[c["backend"]] = own.get(c["backend"], 0) + 1
        rich = pe.rich() or []
        linker_builds = sorted({e["build"] for e in rich if e["product"] == "Linker"})
        facts[exe] = {"pdb": pdbname, "linker_version": f"{pe.linker[0]}.{pe.linker[1]:02d}",
                      "linker_build": linker_builds, "rich": bool(rich),
                      "own_objects_compiler": own, "runtime": pe.facts()["runtime"],
                      "guid": msvcpe.guid_text(pdb.guid), "age": pdb.age, "match": why}
    files = [{"file": f, "sha256": d, "size": os.path.getsize(os.path.join(dirpath, f)), "from": list(h)}
             for f, d, h in inp["files"]]
    url, tag, commit = inp["source"]
    meta = {k: inp[k] for k in ("name", "what", "version", "licence", "notes", "pdb_truth")}
    meta.update({"source": {"git": url, "tag": tag, "commit": commit}, "files": files, "executables": facts})
    with open(os.path.join(dirpath, "input.json"), "w") as f:
        json.dump(meta, f, indent=1)
        f.write("\n")
    lines = [f"{inp['what']}.", "", f"Version {inp['version']}; licence {inp['licence']}.",
             f"Source: {url}, tag {tag}, commit {commit} (in ../../src-msvc/{inp['name']}/).", "",
             "Files (downloaded and checked by scripts/corpus/fetch_msvc.py of fast-decomp):", ""]
    for x in files:
        how = x["from"]
        origin = how[1] if how[0] == "url" else f"member {how[-1]} of {how[1]}"
        lines.append(f"  {x['file']}  {x['size']} bytes  SHA-256 {x['sha256']}")
        lines.append(f"      from {origin}")
    lines += ["", "Toolset (measured on the files):", ""]
    for exe, fx in facts.items():
        comp = ", ".join(f"cl {v} ({n} objects)" for v, n in sorted(fx["own_objects_compiler"].items()))
        lines.append(f"  {exe}: linker {fx['linker_version']}" +
                     (f" (Rich record: link.exe build {', '.join(map(str, fx['linker_build']))})" if fx["rich"]
                      else " (no Rich record)") + f"; the program's own objects: {comp or 'none recorded'}; "
                     f"C runtime: {fx['runtime']}")
        lines.append(f"      {fx['pdb']} matches: GUID {fx['guid']}, age {fx['age']}")
    tp = inp["pdb_truth"]
    lines += ["", inp["notes"], "",
              "Ground truth: scripts/pdb_truth.py EXE PDB"
              + (f" --third-party '{','.join(tp['third_party'])}'" if tp["third_party"] else "")
              + (f" --own-libs {','.join(tp['own_libs'])}" if tp["own_libs"] else ""), ""]
    with open(os.path.join(dirpath, "README"), "w") as f:
        f.write("\n".join(lines))


def main(argv):
    only, source, out = None, True, os.environ.get("FD_CORPUS")
    it = iter(argv)
    for a in it:
        if a == "--only":
            only = set(next(it).split(","))
        elif a == "--no-source":
            source = False
        elif a == "--list":
            for inp in INPUTS:
                print(inp["name"], "-", inp["what"])
            return 0
        elif a in ("-h", "--help"):
            print(__doc__)
            return 0
        elif a.startswith("-"):
            print(f"fetch_msvc: unknown option {a}", file=sys.stderr)
            return 2
        else:
            out = a
    if not out:
        print("fetch_msvc: give OUT or set FD_CORPUS", file=sys.stderr)
        return 2
    for inp in INPUTS:
        if only and inp["name"] not in only:
            continue
        d = os.path.join(out, "msvc", inp["name"])
        os.makedirs(d, exist_ok=True)
        for fname, digest, how in inp["files"]:
            fetch_file(d, fname, digest, how)
        describe(d, inp)
        if source:
            os.makedirs(os.path.join(out, "src-msvc"), exist_ok=True)
            fetch_source(os.path.join(out, "src-msvc"), inp)
        log(f"{inp['name']}: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
