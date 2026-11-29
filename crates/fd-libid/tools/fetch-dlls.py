"""Fetch conda-forge's vc14_runtime / ucrt packages (redistributable runtime DLLs) and the PDB of
each DLL from Microsoft's public symbol server. Data only: nothing downloaded is executed.

usage: python3 -I fetch_dlls.py OUTDIR PKG=VERSION ...    (PKG: vc14_runtime or ucrt)
"""
import io, json, os, subprocess, sys, tarfile, urllib.request, zipfile
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "scripts"))
import msvcpe  # noqa: E402

UA = {"User-Agent": "Microsoft-Symbol-Server/10.0.0.0"}
DLLS = ("vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll", "msvcp140_1.dll", "msvcp140_2.dll",
        "concrt140.dll", "msvcp140_atomic_wait.dll", "msvcp140_codecvt_ids.dll", "ucrtbase.dll")


def get(url, headers=None):
    req = urllib.request.Request(url, headers=headers or {"User-Agent": "corpus-fetch"})
    with urllib.request.urlopen(req, timeout=120) as r:
        return r.read()


def main(out, specs):
    for spec in specs:
        pkg, version = spec.split("=")
        files = json.loads(get(f"https://api.anaconda.org/package/conda-forge/{pkg}/files"))
        cands = sorted((f["basename"] for f in files if f["version"] == version and f["basename"].startswith("win-64/")),
                       key=lambda b: int(b.rsplit("_", 1)[-1].split(".")[0]) if b.rsplit("_", 1)[-1].split(".")[0].isdigit() else 0)
        if not cands:
            print(f"{spec}: no win-64 package"); continue
        base = cands[-1]
        d = os.path.join(out, f"{pkg}-{version}")
        os.makedirs(d, exist_ok=True)
        blob = get(f"https://conda.anaconda.org/conda-forge/{base}")
        open(os.path.join(d, os.path.basename(base)), "wb").write(blob)
        if base.endswith(".conda"):
            z = zipfile.ZipFile(io.BytesIO(blob))
            inner = next(n for n in z.namelist() if n.startswith("pkg-") and n.endswith(".tar.zst"))
            tar_bytes = subprocess.run(["zstd", "-d", "-c"], input=z.read(inner), capture_output=True, check=True).stdout
            tf = tarfile.open(fileobj=io.BytesIO(tar_bytes))
        else:
            tf = tarfile.open(fileobj=io.BytesIO(blob), mode="r:bz2")
        for m in tf.getmembers():
            leaf = os.path.basename(m.name)
            if m.isfile() and leaf.lower() in DLLS:
                open(os.path.join(d, leaf), "wb").write(tf.extractfile(m).read())
        for leaf in sorted(os.listdir(d)):
            if not leaf.lower().endswith(".dll"):
                continue
            pe = msvcpe.PE(open(os.path.join(d, leaf), "rb").read())
            cv = pe.codeview()
            if not cv:
                print(f"{d}/{leaf}: no CodeView record"); continue
            guid, age, path = cv
            name = path.replace("\\", "/").rsplit("/", 1)[-1]
            url = f"https://msdl.microsoft.com/download/symbols/{name}/{msvcpe.symbol_server_id(guid, age)}/{name}"
            target = os.path.join(d, leaf[:-4] + ".pdb")
            try:
                data = get(url, UA)
                open(target, "wb").write(data)
                print(f"{d}/{leaf}: {name} {len(data)} bytes")
            except Exception as e:
                print(f"{d}/{leaf}: {url}: {e}")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2:])
