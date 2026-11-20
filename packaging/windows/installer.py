#!/usr/bin/env python3
import argparse
import subprocess
import tomllib
from pathlib import Path


def main() -> None:
    parser = argparse.ArgumentParser(description="Build the Janjinha Windows installer with NSIS")
    parser.add_argument("stage", type=Path, help="staged Janjinha directory")
    parser.add_argument("output", type=Path, help="destination Setup.exe")
    parser.add_argument("--makensis", default="makensis")
    args = parser.parse_args()

    root = Path(__file__).resolve().parents[2]
    with (root / "Cargo.toml").open("rb") as manifest:
        version = tomllib.load(manifest)["package"]["version"]
    stage = args.stage.resolve()
    executable = stage / "Janjinha.exe"
    if not executable.is_file():
        raise SystemExit(f"staged executable not found: {executable}")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    output = args.output.resolve()
    command = [
        args.makensis,
        f"-DVERSION={version}",
        f"-DSTAGE={stage}",
        f"-DOUTPUT={output}",
        f"-DICON={(root / 'packaging/windows/janjinha.ico').resolve()}",
        str(root / "packaging/windows/installer.nsi"),
    ]
    subprocess.run(command, check=True)
    data = output.read_bytes()
    pe_offset = int.from_bytes(data[60:64], "little") if len(data) >= 64 else 0
    machine = data[pe_offset + 4 : pe_offset + 6]
    if data[:2] != b"MZ" or data[pe_offset : pe_offset + 4] != b"PE\0\0":
        raise SystemExit("NSIS did not produce a valid installer executable")
    if machine != b"\x64\x86":
        raise SystemExit("NSIS did not produce an x86-64 installer")
    if len(data) < 1_000_000:
        raise SystemExit("installer does not contain the staged runtime")
    print(f"Created Janjinha {version} installer: {output} ({len(data)} bytes)")


if __name__ == "__main__":
    main()
