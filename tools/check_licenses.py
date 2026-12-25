"""Check the reviewed Noir license bundle and camera data. Python 3.11+, offline after cargo fetch."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-pc-windows-msvc"
DNG_NOTICE = "This product includes DNG technology under license by Adobe."
FLASHRAW = "cd5e014cad007b836aeccac42a05d99326ee13e3"
# See docs/licenses.md before changing these review pins.
CAMERAS = "34b843b295e547f7ff2801b5901225ec4d73c2908d7cea13039104d7a8e3ff45"
GENERATED = "fd0a00ec5e4597b95c9572fc4d768ba82b1f1257a079a2a121484e76ffa97bf7"
MATRICES = "a3bf9d658cee68f89f87c5f5873c7ea0d919da0e11569346d3566093c89726e6"
COEFFICIENTS = {
    "bayer.bin": "ce061df9875c4bfa96e44aadb317271b23f31a24037ff28f8e8102fa488512ee",
    "xtrans.bin": "a32c9628007ac30cb95081ee2dcfd32ca7c2a346f8e837ca2f6693d75447457f",
}
ZUNE = {
    "zune-core": "f8fbb123d5ed04441e8324a555bfcda0cb1bd28f",
    "zune-jpeg": "fa2c767a01d7d9373911d0bf63e0588553d67e0e",
}


def check(ok, message):
    if not ok:
        raise SystemExit("License check failed: " + message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def cargo(*args):
    return subprocess.check_output(["cargo", *args, "--locked", "--offline"], cwd=ROOT, encoding="utf-8")


def camera_data(source, generated):
    config = tomllib.loads((ROOT / ".cargo/config.toml").read_text(encoding="utf-8"))
    db = {"value": "assets/cameras.json", "force": True, "relative": True}
    check(config.get("env", {}).get("FLASHRAW_CAMERA_DB") == db, "camera table override changed")
    data = json.loads((ROOT / db["value"]).read_bytes())
    check(digest(json.dumps(data, sort_keys=True).encode()) == CAMERAS, "review camera data changes")
    if source:
        raw = source.read_text(encoding="utf-8")
        check(digest(raw.encode()) == MATRICES, "unexpected RAWmakase source revision")
        rows = tomllib.loads(raw)["matrix"]
        for cam in data["cameras"]:
            values = [r["xyz"] for r in rows if r["make"] == cam["canonical_make"]
                      and r["model"] == cam["model"] and r["source"] == "adobe-dng"]
            check(values == [cam["color_matrix"]], "source mismatch for " + cam["model"])
    if generated:
        text = generated.read_text(encoding="utf-8")
        # Cover all generated tables, including lookup keys, defaults and aliases.
        check(digest(text.encode()) == GENERATED, "unexpected FlashRaw cameras.rs contents")
        print(f"Verified {len(data['cameras'])} camera profiles and {len(data['exposures'])} exposures.")


def dependency_notices(text):
    metadata = json.loads(cargo("metadata", "--format-version", "1"))
    packages = {p["name"] + "@" + p["version"]: p for p in metadata["packages"]
                if p["id"] != metadata["resolve"]["root"]}
    labels = set(re.findall(r"^([\w-]+@[\w.+-]+)$", text, re.M))
    check(set(packages) == labels, "review package changes " + str(sorted(labels ^ packages.keys())))
    target = cargo("tree", "--target", TARGET, "--edges", "normal,build", "--prefix", "none", "--format", "{p}")
    active = {n + "@" + v for n, v in re.findall(r"^(\S+) v(\S+)", target, re.M) if n != "noir"}
    check(labels - active == {"libc@0.2.192"} and active <= labels, "review Windows target dependencies")
    for label, p in packages.items():
        folder = Path(p["manifest_path"]).parent
        name = p["name"]
        if name.startswith("flashraw"):
            origin = json.loads((folder / ".cargo_vcs_info.json").read_bytes())
            check(origin["git"]["sha1"] == FLASHRAW, "review " + label)
        if name == "flashraw":
            for filename, expected in COEFFICIENTS.items():
                check(digest((folder / "src/edgeaware" / filename).read_bytes()) == expected, filename)
        if name in ZUNE:
            # These two archives omit a license file. Their upstream LICENSE.md
            # files specify the same MIT grant as the zune-inflate archive.
            sha = json.loads((folder / ".cargo_vcs_info.json").read_bytes())["git"]["sha1"]
            check(sha == ZUNE[name] and sha in text and "Copyright (c) zune-image developers" in text, label)
            continue
        terms = p["license"]
        check(terms in {"MIT", "MIT OR Apache-2.0", "MIT OR Apache-2.0 OR Zlib", "Unlicense OR MIT",
                        "(MIT OR Apache-2.0) AND Unicode-3.0", "Zlib"}, "review license for " + label)
        files = {f.name.upper(): f for f in folder.iterdir() if f.is_file()}
        main = "LICENSE" if terms == "Zlib" else ("LICENSE-MIT" if "LICENSE-MIT" in files else "LICENSE.MD")
        required = [main] + (["LICENSE-UNICODE"] if "Unicode-3.0" in terms else [])
        for key in required:
            check(key in files and files[key].read_text(encoding="utf-8").strip() in text, f"{label} {key}")
    print(f"Verified {len(labels)} dependency labels, {len(active)} active for {TARGET}.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, help="Check the embedded UTF-8 license texts in this executable")
    parser.add_argument("--matrices", type=Path, help="Check an original RAWmakase raw-matrices.toml")
    parser.add_argument("--generated", type=Path, help="Verify the build script's generated cameras.rs")
    args = parser.parse_args()
    notices = ROOT / "THIRD-PARTY-NOTICES.txt"
    text = notices.read_text(encoding="utf-8")
    for marker in (DNG_NOTICE, "Copyright (c) 2026 RAWmakase contributors", "LLVM Exceptions",
                   "Rust Standard Library", "Microsoft Windows and the C runtime", "libdeflate"):
        check(marker in text, "missing " + marker)
    check(text.count("UNICODE LICENSE V3") >= 2, "review both Unicode data notices")
    camera_data(args.matrices, args.generated)
    dependency_notices(text)
    if args.exe:
        binary = args.exe.read_bytes()
        for path in (ROOT / "LICENSE", notices):
            check(path.read_bytes() in binary, "missing verbatim " + path.name)
        print("Verified embedded license and third-party notices.")


if __name__ == "__main__":
    main()
