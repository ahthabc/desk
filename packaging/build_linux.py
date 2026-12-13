"""Build native Linux packages from one staged Flutter bundle."""
from pathlib import Path
import shutil
import subprocess
import tempfile
from package import HERE, copy_bundle, copy_file, output, require, run, verify_vpx_notice

LINUX = HERE / "linux"
ICON = "usr/share/icons/hicolor/512x512/apps/desk.png"
AGENT = "usr/bin/desk-agent"
APP = "usr/lib/desk/desk-app"
FFI = "usr/lib/desk/lib/libdesk_ffi.so"
ENTRIES = ("usr/lib/systemd/system/desk-agent.service",
           "usr/lib/systemd/user/desk-worker.service",
           "usr/share/applications/desk-app.desktop")


def make_deb(root, version, name):
    # Resolve the actual libvpx ABI and GTK dependencies on the build distribution.
    control = root / "DEBIAN"
    (root / "debian").mkdir()
    (root / "debian/control").write_text("Source: desk\n")
    binaries = [root / AGENT, root / APP] + list(root.glob("usr/lib/desk/lib/*.so*"))
    deps = output("dpkg-shlibdeps", "-O", "-lusr/lib/desk/lib", *binaries, cwd=root)
    shutil.rmtree(root / "debian")
    # Never require debian/ and DEBIAN/ to coexist on a host bind mount.
    control.mkdir()
    require(deps.startswith("shlibs:Depends="), "Missing Debian shared library dependencies")
    arch = output("dpkg", "--print-architecture")
    (control / "control").write_text(f"""Package: desk
Version: {version}-1
Architecture: {arch}
Maintainer: Desk <desk@localhost>
Depends: systemd, systemd-sysv, libsecret-1-0, zenity | kdialog, fonts-wqy-microhei | fonts-noto-cjk | fonts-wqy-zenhei, {deps.split('=', 1)[1]}
Description: Desk remote desktop client and agent
""")
    scripts = {
        "postinst": ('[ "$1" = configure ] || exit 0\n' + (LINUX / "configure").read_text()),
        "prerm": ('[ "$1" = remove ] || exit 0\n' + (LINUX / "remove").read_text()),
        "postrm": 'if [ "$1" = remove ] && [ -d /run/systemd/system ]; then systemctl daemon-reload; fi\n',
    }
    for script, body in scripts.items():
        path = control / script
        path.write_text("#!/bin/sh\n" + body)
        path.chmod(0o755)
    deb = root.parent / f"{name}-{arch}.deb"
    run("dpkg-deb", "--build", "--root-owner-group", root, deb)
    run("dpkg-deb", "--extract", deb, root.parent / "deb")
    return deb


def make_rpm(root, version, name):
    # Keep rpmbuild's generated shell fragments independent of output path quoting.
    with tempfile.TemporaryDirectory(dir="/tmp") as temp:
        top = Path(temp)
        (top / "SOURCES").mkdir()
        (top / "SOURCES/usr").symlink_to(root / "usr")
        for script in ("configure", "remove"):
            copy_file(LINUX / script, top / "SOURCES" / script)
        run("rpmbuild", "-bb", "--define", f"_topdir {top}", "--define", f"_tmppath {top}",
            "--define", f"desk_version {version}", LINUX / "desk.spec")
        built, = (top / "RPMS").glob("*/*.rpm")
        rpm = root.parent / f"{name}-{built.parent.name}.rpm"
        shutil.copyfile(built, rpm)
    expanded = root.parent / "rpm"
    expanded.mkdir()
    with subprocess.Popen(["rpm2cpio", rpm], stdout=subprocess.PIPE) as source:
        run("cpio", "-idm", "--no-absolute-filenames", cwd=expanded, stdin=source.stdout)
        require(source.wait() == 0, "RPM extraction failed")
    return rpm


def build(args, work, name):
    root = work / "root"
    copy_bundle(args.app, root / "usr/lib/desk")
    copy_file(args.agent, root / AGENT, 0o755)
    # Both desktop and system service modes use the same executable.
    companion = root / "usr/lib/desk/desk-agent"
    companion.unlink(missing_ok=True)
    companion.symlink_to("../../bin/desk-agent")
    copy_file(args.app / "data/desk.png", root / ICON)
    for path in ENTRIES:
        copy_file(LINUX / Path(path).name, root / path)
    for path in (AGENT, APP, FFI):
        run("readelf", "--file-header", root / path, stdout=subprocess.DEVNULL)
    (root / APP).chmod(0o755)
    # RPM's automatic dependency scanner considers shared objects with execute bits.
    for library in root.glob("usr/lib/desk/lib/*.so*"):
        library.chmod(0o755)
    packages = []
    if args.format in ("both", "rpm"):
        packages.append(make_rpm(root, args.version, name))
    if args.format in ("both", "deb"):
        packages.append(make_deb(root, args.version, name))
    for package in packages:
        extracted = work / package.suffix[1:]
        verify_vpx_notice(extracted / "usr/lib/desk/data/libvpx.txt")
        for path in (AGENT, APP, FFI, *ENTRIES, ICON, "usr/lib/desk/desk-agent"):
            require((extracted / path).read_bytes() == (root / path).read_bytes(),
                    f"Unexpected content in {package.name}: {path}")
    return packages
