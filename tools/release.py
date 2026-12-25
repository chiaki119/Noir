"""Build, audit and package Noir for x64 Windows. Requires Python 3.11+ and MSVC."""
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

ROOT = Path(__file__).resolve().parents[1]
DIST = ROOT / "dist"
TARGET = "x86_64-pc-windows-msvc"


def output(*args, env=None):
    return subprocess.check_output(args, cwd=ROOT, env=env, encoding="utf-8")


def remaps(metadata):
    home = Path.home()
    folders = [
        (home, "/__profile__"),
        (Path(os.environ.get("CARGO_HOME", home / ".cargo")), "/cargo"),
        (Path(os.environ.get("RUSTUP_HOME", home / ".rustup")), "/rustup"),
        (ROOT, "/noir"),
        (Path(metadata["target_directory"]), "/target"),
        (Path(metadata.get("build_directory", metadata["target_directory"])), "/build"),
    ]
    paths = {}
    for folder, alias in folders:
        path = ROOT / folder
        for absolute in (path.absolute(), path.resolve()):
            for value in (str(absolute), absolute.as_posix()):
                paths[value] = alias
                paths[value[:1].swapcase() + value[1:]] = alias
    # rustc uses the last matching prefix, so the most specific roots go last.
    return sorted(paths.items(), key=lambda pair: len(pair[0]))


def artifacts(messages, root_id, camera_id):
    binaries, databases = set(), set()
    for line in messages.splitlines():
        if not line.startswith("{"):
            continue
        msg = json.loads(line)
        if (msg.get("reason") == "compiler-artifact" and msg["package_id"] == root_id
                and msg["target"]["name"] == "noir" and "bin" in msg["target"]["kind"]
                and not msg["profile"]["test"] and msg["executable"]):
            binaries.add(Path(msg["executable"]))
        if msg.get("reason") == "build-script-executed" and msg["package_id"] == camera_id:
            databases.add(Path(msg["out_dir"]) / "cameras.rs")
    if len(binaries) != 1 or len(databases) != 1:
        raise SystemExit("Expected one Noir binary and one FlashRaw camera database from Cargo.")
    return binaries.pop(), databases.pop()


def verify_binary(binary, paths):
    pe = int.from_bytes(binary[60:64], "little")
    if (binary[:2] != b"MZ" or pe < 64 or binary[pe:pe + 6] != b"PE\0\0\x64\x86"
            or binary[pe + 24:pe + 26] != b"\x0b\x02"
            or struct.unpack_from("<H", binary, pe + 22)[0] & 0x2002 != 2):
        raise SystemExit("Cargo did not produce an x64 PE32+ executable.")

    # Byte searches also catch wide strings at odd offsets in data sections.
    normalized = binary.lower().replace(b"\\", b"/")
    forbidden = {"/users/", "/documents and settings/", "/home/"}
    for username in {Path.home().name, os.environ.get("USERNAME")} - {None, ""}:
        forbidden.add(f"/{username}/")
    for source, _ in paths:
        forbidden.add(source.replace("\\", "/"))
    for encoding in ("utf-8", "utf-16-le"):
        if any(s.encode(encoding).lower() in normalized for s in forbidden):
            raise SystemExit("Found a local build path or user profile in the executable.")
        # MSVC can emit a CodeView record with the bare filename noir.pdb.
        suffix = ".pdb".encode(encoding)
        basename = "noir.pdb".encode(encoding)
        at = normalized.find(suffix)
        while at != -1:
            start = at + len(suffix) - len(basename)
            if (not normalized.startswith(basename, start)
                    or normalized.endswith(("/".encode(encoding), ":".encode(encoding)), 0, start)):
                raise SystemExit("Found an unexpected debug symbol path in the executable.")
            at = normalized.find(suffix, at + len(suffix))


def package(binary, version):
    files = {
        "Noir.exe": binary,
        "LICENSE": (ROOT / "LICENSE").read_bytes(),
        "THIRD-PARTY-NOTICES.txt": (ROOT / "THIRD-PARTY-NOTICES.txt").read_bytes(),
        "README.txt": (ROOT / "docs/portable.txt").read_bytes(),
    }
    DIST.mkdir(exist_ok=True)
    with TemporaryDirectory(dir=DIST) as staging:
        exe = Path(staging) / "Noir.exe"
        exe.write_bytes(binary)
        bundle = Path(staging) / f"Noir-{version}-windows-x64.zip"
        with ZipFile(bundle, "w") as archive:
            for name, data in files.items():
                # ZipInfo keeps the archive timestamp independent of the build clock.
                archive.writestr(ZipInfo(name), data, compress_type=ZIP_DEFLATED, compresslevel=9)
        with ZipFile(bundle) as archive:
            if archive.namelist() != list(files) or any(archive.read(k) != v for k, v in files.items()):
                raise SystemExit("Portable archive verification failed.")
        checksums = Path(staging) / "SHA256SUMS.txt"
        lines = [f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n" for p in (bundle, exe)]
        checksums.write_text("".join(lines), encoding="ascii", newline="\n")
        for path in (bundle, exe, checksums):
            path.replace(DIST / path.name)
        print("".join(lines), end="")


def main():
    if f"host: {TARGET}" not in output("rustc", "-vV").splitlines():
        raise SystemExit(f"Use the {TARGET} Rust toolchain.")
    metadata = json.loads(output("cargo", "metadata", "--format-version", "1", "--locked"))
    root_id = metadata["resolve"]["root"]
    packages = metadata["packages"]
    version = next(p["version"] for p in packages if p["id"] == root_id)
    camera_id, = [p["id"] for p in packages if p["name"] == "flashraw-camera-db"]
    paths = remaps(metadata)
    # Encoded flags replace Cargo's target rustflags. Keep the portable CRT.
    flags = ["-Ctarget-feature=+crt-static", "-Clink-arg=/Brepro"]
    flags.extend(f"--remap-path-prefix={src}={dst}" for src, dst in paths)
    env = os.environ.copy()
    env.pop("RUSTFLAGS", None)
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(flags)
    messages = output("cargo", "build", "--release", "--locked", "--bin", "noir",
                      "--target", TARGET, "--message-format=json-render-diagnostics", env=env)
    exe, generated = artifacts(messages, root_id, camera_id)
    binary = exe.read_bytes()
    verify_binary(binary, paths)
    subprocess.run([sys.executable, "tools/check_licenses.py", "--generated", generated,
                    "--exe", exe], cwd=ROOT, check=True)
    package(binary, version)


if __name__ == "__main__":
    main()
