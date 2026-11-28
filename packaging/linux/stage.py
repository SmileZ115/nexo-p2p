#!/usr/bin/env python3
"""Stage the GStreamer components needed by Janjinha for a Linux x86-64 AppImage."""

import argparse
from datetime import date
from pathlib import Path
import re
import shutil
import subprocess
import tomllib

HERE = Path(__file__).resolve().parent
PROJECT = HERE.parents[1]
APP_ID = "io.github.SmileZ115.Janjinha"
MULTIARCH = "x86_64-linux-gnu"
NSS_MODULES = ("libsoftokn3.so", "libfreeblpriv3.so", "libfreebl3.so", "libnssdbm3.so", "libnssckbi.so")
PLUGINS = (
    "app", "audioconvert", "audiomixer", "audioresample", "audiotestsrc", "coreelements", "dtls",
    "jpeg", "nice", "openh264", "opus",
    "pipewire", "pulseaudio", "rtp", "rtpmanager", "sctp", "srtp", "typefindfunctions",
    "va", "video4linux2", "videoconvertscale", "videofilter", "videoparsersbad", "videorate", "videotestsrc", "volume", "vpx", "webrtc", "ximagesrc",
)
# Audio/video servers and the display belong to the desktop session. Their
# client libraries stay with the host to match the system's own configuration.
# libgio and libmount come from Debian and need libselinux, even if the host
# distribution builds its own libraries without SELinux support.
HOST_LIBRARIES = {
    "ld-linux-x86-64.so.2", "libc.so.6", "libm.so.6", "libdl.so.2", "libpthread.so.0",
    "librt.so.1", "libresolv.so.2", "libgcc_s.so.1", "libstdc++.so.6", "libpulse.so.0",
    "libpipewire-0.3.so.0", "libX11.so.6", "libXext.so.6", "libXdamage.so.1",
    "libXfixes.so.3", "libxcb.so.1", "libXau.so.6", "libXdmcp.so.6",
    "libudev.so.1", "libsystemd.so.0", "libdbus-1.so.3",
    "libva.so.2", "libva-drm.so.2", "libdrm.so.2",
}


def dependencies(elf):
    table = subprocess.check_output(["readelf", "-dW", elf], text=True)
    return re.findall(r"\(NEEDED\)\s+Shared library: \[(.+?)\]", table)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("sysroot", type=Path)
    parser.add_argument("appdir", type=Path)
    parser.add_argument("--pipewire-root", type=Path, help="separate sysroot with a newer PipeWire client")
    parser.add_argument(
        "--pipewire-plugin",
        type=Path,
        help="newer libgstpipewire.so while keeping the host PipeWire client library",
    )
    args = parser.parse_args()
    root = args.sysroot.resolve()
    app = args.appdir.resolve()
    lib = root / "usr/lib" / MULTIARCH
    lookup = [lib, root / "lib" / MULTIARCH, root / "usr/lib"]
    pipewire = args.pipewire_root.resolve() if args.pipewire_root else None
    pipewire_plugin = args.pipewire_plugin.resolve() if args.pipewire_plugin else None
    if pipewire and pipewire_plugin:
        parser.error("use either --pipewire-root or --pipewire-plugin, not both")
    if pipewire_plugin and not pipewire_plugin.is_file():
        parser.error(f"PipeWire plugin not found: {pipewire_plugin}")
    pipewire_lib = pipewire / "usr/lib" / MULTIARCH if pipewire else lib
    host_libraries = set(HOST_LIBRARIES)
    if pipewire:
        lookup.insert(0, pipewire_lib)
        host_libraries.remove("libpipewire-0.3.so.0")
    if app.exists():
        parser.error("use a new AppDir so the package only contains these files")
    for subdir in ("usr/bin", "usr/lib/gstreamer-1.0", "usr/libexec", "usr/share/janjinha"):
        (app / subdir).mkdir(parents=True)

    shutil.copy2(args.binary, app / "usr/bin/janjinha")
    for name in ("AppRun", "janjinha.png"):
        shutil.copy2(HERE / name, app)
    with (PROJECT / "Cargo.toml").open("rb") as manifest:
        version = tomllib.load(manifest)["package"]["version"]
    desktop = (HERE / "janjinha.desktop").read_text(encoding="utf-8")
    desktop = desktop.rstrip() + f"\nX-AppImage-Version={version}\n"
    (app / "janjinha.desktop").write_text(desktop, encoding="utf-8")
    applications = app / "usr/share/applications"
    applications.mkdir(parents=True)
    (applications / f"{APP_ID}.desktop").write_text(desktop, encoding="utf-8")
    icons = app / "usr/share/icons/hicolor/256x256/apps"
    icons.mkdir(parents=True)
    shutil.copy2(HERE / "janjinha.png", icons / "janjinha.png")
    metainfo = app / "usr/share/metainfo"
    metainfo.mkdir(parents=True)
    metadata = (HERE / f"{APP_ID}.metainfo.xml").read_text(encoding="utf-8")
    (metainfo / f"{APP_ID}.metainfo.xml").write_text(
        metadata.format(version=version, date=date.today().isoformat()), encoding="utf-8"
    )
    (app / "AppRun").chmod(0o755)
    shutil.copy2(HERE / "janjinha.png", app / ".DirIcon")
    for document in ("README.md", "TERCEIROS.md"):
        shutil.copy2(PROJECT / document, app / "usr/share/janjinha")
    notices = app / "usr/share/janjinha/Licencas"
    notices.mkdir()
    for license_file in (PROJECT / "assets/fonts").glob("*-OFL.txt"):
        shutil.copy2(license_file, notices / license_file.name)
    for license_file in (PROJECT / "assets/emotes").glob("*.txt"):
        shutil.copy2(license_file, notices / license_file.name)
    for copyright_file in (root / "usr/share/doc").glob("*/copyright"):
        shutil.copy2(copyright_file, notices / f"{copyright_file.parent.name}.txt")
    if pipewire:
        for copyright_file in (pipewire / "usr/share/doc").glob("*/copyright"):
            shutil.copy2(copyright_file, notices / f"{copyright_file.parent.name}-pipewire.txt")
    for license_file in (root / "usr/share/common-licenses").glob("*"):
        if license_file.is_file():
            shutil.copy2(license_file, notices / f"{license_file.name}.txt")

    scanner, = lib.glob("gstreamer*/gstreamer-1.0/gst-plugin-scanner")
    shutil.copy2(scanner, app / "usr/libexec/gst-plugin-scanner")
    for plugin in PLUGINS:
        name = f"libgst{plugin}.so"
        if plugin == "pipewire" and pipewire_plugin:
            source = pipewire_plugin
        else:
            plugin_lib = pipewire_lib if plugin == "pipewire" else lib
            source = plugin_lib / "gstreamer-1.0" / name
        shutil.copy2(source, app / "usr/lib/gstreamer-1.0" / name)

    pending = [app / "usr/bin/janjinha", app / "usr/libexec/gst-plugin-scanner",
               *(app / "usr/lib/gstreamer-1.0").glob("*.so")]
    seen = set(host_libraries)
    # GLib loads the TLS backend dynamically.
    for name in ("gio/modules/libgiognutls.so",):
        target = app / "usr/lib" / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(lib / name, target)
        pending.append(target)
        seen.add(target.name)
    if pipewire:
        (app / "usr/share/pipewire").mkdir()
        shutil.copy2(pipewire / "usr/share/pipewire/client.conf", app / "usr/share/pipewire")
        (app / "usr/lib/pipewire-0.3").mkdir()
        modules = ("adapter", "client-device", "client-node", "metadata", "protocol-native", "session-manager")
        for module in modules:
            name = f"pipewire-0.3/libpipewire-module-{module}.so"
            target = app / "usr/lib" / name
            shutil.copy2(pipewire_lib / name, target)
            pending.append(target)
            seen.add(target.name)
        for folder in ("audioconvert", "support", "videoconvert"):
            relative = Path("spa-0.2") / folder
            shutil.copytree(pipewire_lib / relative, app / "usr/lib" / relative)
            pending.extend((app / "usr/lib" / relative).glob("*.so"))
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
    # The build workspace can use umask 077. AppImage contents must still be
    # readable by the user who downloads the package, and every directory must
    # be traversable. Preserve executable bits from binaries and scripts.
    for path in (app, *app.rglob("*")):
        mode = path.stat().st_mode
        path.chmod(mode | 0o044 | (0o011 if path.is_dir() or mode & 0o111 else 0))
    print(f"{len(seen - host_libraries)} shared libraries and {len(PLUGINS)} GStreamer plugins staged")


if __name__ == "__main__":
    main()
