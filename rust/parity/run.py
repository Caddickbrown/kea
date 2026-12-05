#!/usr/bin/env python3
"""Parity check: runs the C# and the Rust code on the same inputs and lists every difference.

usage: python3 -I rust/parity/run.py [--dotnet PATH] [--keep]

Needs the .NET 8 SDK (DOTNET_ROOT or --dotnet) and cargo. Writes into a temporary folder.
Differences listed in KNOWN are expected and explained; anything else fails the run.
"""
import argparse, hashlib, json, os, re, shutil, subprocess, sys, tempfile, zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
RUST = os.path.dirname(HERE)
FIXTURES = os.path.join(HERE, "fixtures")

# Differences that are expected, each with the reason. Keys are "section[index]" paths.
KNOWN = {
    # "a" * 119 + an emoji: the 120-unit cut falls inside the emoji. C# keeps half of it, a lone
    # surrogate that is not valid text (it turns into U+FFFD or fails on disk); Rust drops the
    # half character.
    r"sanitize\[18\]": "C# cuts an emoji in half at 120 UTF-16 units; Rust drops the broken half",
    # Non-JPEG pages (PNG, GIF, WebP, progressive and CMYK JPEG) are re-encoded before going into
    # a PDF. ImageSharp and jpeg-encoder are different JPEG encoders, so the bytes differ; the PDF
    # structure (objects, page sizes, colour spaces, offsets table) is checked separately and
    # matches.
    r"file:(mixed|merged-all)\.pdf bytes": "re-encoded pages come from a different JPEG encoder; PDF structure matches",
    # Decoding the same JPEGs: Rust stays within 15 levels (mean 0.26) of libjpeg, the reference
    # decoder; ImageSharp 2.1 is the one that drifts (up to 73). Sizes match.
    r"file:stitched\.png pixels": "JPEG decoders differ; Rust is the one closer to libjpeg; sizes match",
    # Scaling down uses ImageSharp's bicubic vs image's Catmull-Rom filter: same size, slightly
    # different edge pixels.
    r"file:stitched-small\.png pixels": "different resize filter; same size",
    # Alpha blending onto the transparent canvas rounds differently by at most 1 level.
    r"file:stitched-lossless\.png pixels": "alpha blending rounds by at most 1 level",
}


def setup(work, lib):
    os.makedirs(os.path.join(work, "unique"))
    for n in ["a.pdf", "a (2).pdf", "b.", "c"]:
        open(os.path.join(work, "unique", n), "w").close()
    base = os.path.dirname(lib)
    os.makedirs(os.path.join(lib, "Some Comic"))
    with open(os.path.join(lib, "Some Comic", "(1) First.pdf"), "w") as f:
        f.write("pdf")
    with open(os.path.join(lib, "Some Comic", ".kea-meta.json"), "w") as f:
        f.write('{"url":"https://www.webtoons.com/en/action/x/list?title_no=1","format":"cbz","comicFolders":true,'
                '"chapterFolders":false,"lastChapter":3,"recheckIntervalDays":7,"lastCheckedAt":null}')
    os.makedirs(os.path.join(lib, "Off"))
    with open(os.path.join(lib, "Off", ".kea-meta.json"), "w") as f:
        f.write('{"url":"u","recheckIntervalDays":0}')
    os.makedirs(os.path.join(lib, "Broken"))
    with open(os.path.join(lib, "Broken", ".kea-meta.json"), "w") as f:
        f.write('{"url":')
    sorted_dir = os.path.join(lib, "Sorted")
    os.makedirs(sorted_dir)
    for n in ["(10) b.pdf", "(2) a.pdf", "(1) c.cbz", "Ep9", "ep10", ".hidden", "Ünï.pdf", "日本.cbz", "a&b+c.pdf"]:
        with open(os.path.join(sorted_dir, n), "w") as f:
            f.write(n * 3)
    os.makedirs(os.path.join(sorted_dir, "sub folder"))
    os.makedirs(os.path.join(lib, ".kea-state"))
    with open(os.path.join(base, "secret.txt"), "w") as f:
        f.write("secret")
    os.symlink(base, os.path.join(lib, "escape"))
    os.symlink(os.path.join(base, "secret.txt"), os.path.join(lib, "linked.txt"))


def run(cmd, **kw):
    r = subprocess.run(cmd, capture_output=True, text=True, **kw)
    if r.returncode != 0:
        sys.exit(f"failed: {' '.join(cmd)}\n{r.stdout[-3000:]}\n{r.stderr[-3000:]}")
    return r


def sha(path):
    return hashlib.sha256(open(path, "rb").read()).hexdigest()


def zip_entries(path):
    with zipfile.ZipFile(path) as z:
        return [(i.filename, i.CRC, i.file_size) for i in z.infolist()]


def pdf_skeleton(path):
    """The PDF with every stream body and its /Length removed, for comparing structure."""
    data = open(path, "rb").read()
    data = re.sub(rb"stream\n.*?\nendstream", b"stream...endstream", data, flags=re.S)
    data = re.sub(rb"/Length \d+", b"/Length N", data)
    return data.decode("latin-1").split("xref")[0]


def compare(a, b, path, diffs):
    if isinstance(a, dict) and isinstance(b, dict):
        for k in sorted(set(a) | set(b)):
            compare(a.get(k, "<missing>"), b.get(k, "<missing>"), f"{path}.{k}" if path else k, diffs)
    elif isinstance(a, list) and isinstance(b, list):
        for i in range(max(len(a), len(b))):
            compare(a[i] if i < len(a) else "<missing>", b[i] if i < len(b) else "<missing>", f"{path}[{i}]", diffs)
    elif a != b:
        diffs.append((path, a, b))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dotnet", default=os.path.join(os.environ.get("DOTNET_ROOT", ""), "dotnet") if os.environ.get("DOTNET_ROOT") else "dotnet")
    ap.add_argument("--keep", action="store_true")
    args = ap.parse_args()

    tmp = os.path.realpath(tempfile.mkdtemp(prefix="kea-parity-"))
    work, lib = os.path.join(tmp, "work"), os.path.join(tmp, "base", "library")
    os.makedirs(os.path.dirname(lib))
    setup(work, lib)
    cases = os.path.join(HERE, "cases.json")

    print("building and running the C# probe ...")
    run([args.dotnet, "run", "-c", "Release", "--project", os.path.join(HERE, "dotnet"), "-p:NuGetAudit=false", "--",
         cases, os.path.join(tmp, "cs.json"), work, lib, FIXTURES], env={**os.environ, "DOTNET_CLI_TELEMETRY_OPTOUT": "1", "DOTNET_NOLOGO": "1"})
    print("building and running the Rust probe ...")
    run(["cargo", "run", "-q", "--release", "-p", "kea-parity", "--", cases, os.path.join(tmp, "rs.json"), work, lib, FIXTURES], cwd=RUST)

    cs = json.load(open(os.path.join(tmp, "cs.json")))
    rs = json.load(open(os.path.join(tmp, "rs.json")))
    stitched = rs.pop("stitchedVsCs")

    diffs = []
    compare(cs, rs, "", diffs)

    # Files: byte-identical where the C# output is deterministic, structure otherwise.
    cdir, rdir = os.path.join(work, "cs"), os.path.join(work, "rs")
    for name in ["jpeg-only.pdf", "merged-jpegs.pdf"]:
        if sha(os.path.join(cdir, name)) != sha(os.path.join(rdir, name)):
            diffs.append((f"file:{name} bytes", sha(os.path.join(cdir, name)), sha(os.path.join(rdir, name))))
    for name in ["mixed.pdf", "merged-all.pdf"]:
        if pdf_skeleton(os.path.join(cdir, name)) != pdf_skeleton(os.path.join(rdir, name)):
            diffs.append((f"file:{name} structure", "C#", "Rust"))
        if sha(os.path.join(cdir, name)) != sha(os.path.join(rdir, name)):
            diffs.append((f"file:{name} bytes", "C#", "Rust"))
    for name in ["(1) all.cbz", "(2) jpegs.cbz", "merged.cbz"]:
        a, b = zip_entries(os.path.join(cdir, name)), zip_entries(os.path.join(rdir, name))
        if a != b:
            diffs.append((f"file:{name} entries", a, b))
    for name, v in stitched.items():
        if "otherSize" in v or v.get("maxDiff", 0) != 0:
            diffs.append((f"file:{name} pixels", "C#", v))

    known = [d for d in diffs if any(re.fullmatch(k, d[0]) for k in KNOWN)]
    unknown = [d for d in diffs if d not in known]
    total = sum(len(v) if isinstance(v, (list, dict)) else 1 for v in cs.values())
    print(f"\ncompared {total} cases and 10 output files")
    for path, a, b in known:
        reason = next(KNOWN[k] for k in KNOWN if re.fullmatch(k, path))
        print(f"  expected  {path}: {reason}")
    for path, a, b in unknown:
        print(f"  DIFFERENT {path}\n      C#:   {json.dumps(a, ensure_ascii=False)[:400]}\n      Rust: {json.dumps(b, ensure_ascii=False)[:400]}")
    print(f"\n{len(unknown)} unexplained difference(s), {len(known)} explained")
    if args.keep:
        print("outputs kept in", tmp)
    else:
        shutil.rmtree(tmp, ignore_errors=True)
    sys.exit(1 if unknown else 0)


if __name__ == "__main__":
    main()
