#!/usr/bin/env python3
"""Stage the Janjinha executable and its GStreamer MSVC x64 runtime."""

import argparse
from pathlib import Path
import re
import shutil
import subprocess


PROJECT = Path(__file__).resolve().parents[2]
PLUGINS = (
    "amfcodec", "app", "audioconvert", "audiomixer", "audioresample", "audiotestsrc", "coreelements", "d3d11",
    "dtls", "jpeg", "mediafoundation", "nice", "ogg",
    "openh264", "opus", "rtp", "rtpmanager", "sctp", "srtp", "typefindfunctions",
    "videoconvertscale", "videofilter", "videoparsersbad", "videorate", "videotestsrc", "volume", "vpx",
    "wasapi", "wasapi2", "webrtc",
)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("gstreamer", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    destination = args.destination
    if destination.exists():
        parser.error("use a new destination directory")
    plugins = destination / "lib/gstreamer-1.0"
    plugins.mkdir(parents=True)
    executable = destination / "Janjinha.exe"
    scanner = destination / "gst-plugin-scanner.exe"
    shutil.copy2(args.binary, executable)
    shutil.copy2(args.gstreamer / "libexec/gstreamer-1.0" / scanner.name, scanner)
    for plugin in PLUGINS:
        name = f"gst{plugin}.dll"
        shutil.copy2(args.gstreamer / "lib/gstreamer-1.0" / name, plugins / name)
    for name in ("README.md", "TERCEIROS.md"):
        shutil.copy2(PROJECT / name, destination)

    notices = destination / "Licencas"
    notices.mkdir()
    for license_file in (PROJECT / "assets/fonts").glob("*-OFL.txt"):
        shutil.copy2(license_file, notices / license_file.name)
    for license_file in (PROJECT / "assets/emotes").glob("*.txt"):
        shutil.copy2(license_file, notices / license_file.name)

    available = {path.name.lower(): path for path in (args.gstreamer / "bin").glob("*.dll")}
    pending = [executable, scanner, *plugins.glob("*.dll")]
    copied = set()
    tls = destination / "lib/gio/modules/gioopenssl.dll"
    tls.parent.mkdir(parents=True)
    shutil.copy2(args.gstreamer / "lib/gio/modules/gioopenssl.dll", tls)
    pending.append(tls)
    external = set()
    while pending:
        binary = pending.pop()
        imports = subprocess.check_output(["objdump", "-p", binary], text=True)
        for dependency in re.findall(r"DLL Name:\s+(\S+)", imports):
            name = dependency.lower()
            original = available.get(name)
            if original is None:
                external.add(name)
            elif name not in copied:
                target = destination / original.name
                shutil.copy2(original, target)
                pending.append(target)
                copied.add(name)
    print(f"{len(copied)} runtime DLLs and {len(PLUGINS)} plugins staged")
    print("External DLLs:", ", ".join(sorted(external)))


if __name__ == "__main__":
    main()
