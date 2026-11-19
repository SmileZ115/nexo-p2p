#!/usr/bin/env python3
"""Stage the GStreamer components needed by Nexo for a Linux x86-64 AppImage."""

import argparse
from pathlib import Path
import re
import shutil
import subprocess

HERE = Path(__file__).resolve().parent
PROJECT = HERE.parents[1]
MULTIARCH = "x86_64-linux-gnu"
NSS_MODULES = ("libsoftokn3.so", "libfreeblpriv3.so", "libfreebl3.so", "libnssdbm3.so", "libnssckbi.so")
PLUGINS = (
    "app", "audioconvert", "audioresample", "audiotestsrc", "coreelements", "dtls",
    "nice", "opus", "pipewire", "pulseaudio", "rtp", "rtpmanager", "sctp", "srtp",
    "videoconvertscale", "videorate", "videotestsrc", "vpx", "webrtc", "ximagesrc",
)
# Audio/video servers and the display belong to the desktop session. Their
# client libraries stay with the host to match the system's own configuration.
HOST_LIBRARIES = {
    "ld-linux-x86-64.so.2", "libc.so.6", "libm.so.6", "libdl.so.2", "libpthread.so.0",
    "librt.so.1", "libresolv.so.2", "libgcc_s.so.1", "libstdc++.so.6", "libpulse.so.0",
    "libpipewire-0.3.so.0", "libX11.so.6", "libXext.so.6", "libXdamage.so.1",
    "libXfixes.so.3", "libxcb.so.1", "libXau.so.6", "libXdmcp.so.6",
    "libudev.so.1",
}


def dependencies(elf):
    table = subprocess.check_output(["readelf", "-dW", elf], text=True)
    return re.findall(r"\(NEEDED\)\s+Shared library: \[(.+?)\]", table)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("sysroot", type=Path)
    parser.add_argument("appdir", type=Path)
    args = parser.parse_args()
    root = args.sysroot.resolve()
    app = args.appdir.resolve()
    lib = root / "usr/lib" / MULTIARCH
    lookup = [lib, root / "lib" / MULTIARCH, root / "usr/lib"]
    if app.exists():
        parser.error("use a new AppDir so the package only contains these files")
    for subdir in ("usr/bin", "usr/lib/gstreamer-1.0", "usr/libexec", "usr/share/nexo-p2p"):
        (app / subdir).mkdir(parents=True)

    shutil.copy2(args.binary, app / "usr/bin/nexo-p2p")
    for name in ("AppRun", "nexo-p2p.desktop", "nexo-p2p.png"):
        shutil.copy2(HERE / name, app)
    (app / "AppRun").chmod(0o755)
    shutil.copy2(HERE / "nexo-p2p.png", app / ".DirIcon")
    for document in ("README.md", "TERCEIROS.md"):
        shutil.copy2(PROJECT / document, app / "usr/share/nexo-p2p")
    shutil.copy2(PROJECT / "ui/assistir.html", app / "usr/share/nexo-p2p/Nexo-Assistir.html")
    notices = app / "usr/share/nexo-p2p/Licencas"
    notices.mkdir()
    for copyright_file in (root / "usr/share/doc").glob("*/copyright"):
        shutil.copy2(copyright_file, notices / f"{copyright_file.parent.name}.txt")
    for license_file in (root / "usr/share/common-licenses").glob("*"):
        if license_file.is_file():
            shutil.copy2(license_file, notices / f"{license_file.name}.txt")

    scanner, = lib.glob("gstreamer*/gstreamer-1.0/gst-plugin-scanner")
    shutil.copy2(scanner, app / "usr/libexec/gst-plugin-scanner")
    for plugin in PLUGINS:
        name = f"libgst{plugin}.so"
        shutil.copy2(lib / "gstreamer-1.0" / name, app / "usr/lib/gstreamer-1.0" / name)

    pending = [app / "usr/bin/nexo-p2p", app / "usr/libexec/gst-plugin-scanner",
               *(app / "usr/lib/gstreamer-1.0").glob("*.so")]
    seen = set(HOST_LIBRARIES)
    while pending:
        elf = pending.pop()
        for name in dependencies(elf):
            if name in seen:
                continue
            origin = next((folder / name for folder in lookup if (folder / name).is_file()), None)
            if origin is None:
                raise FileNotFoundError(f"{name} required by {elf.name} is missing from the sysroot")
            copy = app / "usr/lib" / name
            shutil.copy2(origin, copy)
            pending.append(copy)
            seen.add(name)
            if name == "libnss3.so":
                # libsrtp uses NSS, which loads its crypto modules with dlopen.
                for module in NSS_MODULES:
                    extra = origin.parent / module
                    target = app / "usr/lib" / module
                    shutil.copy2(extra, target)
                    pending.append(target)
                    seen.add(module)
                    check = extra.with_suffix(".chk")
                    if check.is_file():
                        shutil.copy2(check, app / "usr/lib" / check.name)
    print(f"{len(seen - HOST_LIBRARIES)} shared libraries and {len(PLUGINS)} GStreamer plugins staged")


if __name__ == "__main__":
    main()
