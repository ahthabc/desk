"""Build a per-machine MSI with WiX 5 and verify the embedded payload."""
from collections import Counter
import hashlib
import re

from package import HERE, copy_bundle, copy_file, require, run, setting, verify_vpx_notice


def architecture(path):
    with path.open("rb") as binary:
        require(binary.read(2) == b"MZ", f"Invalid executable: {path}")
        binary.seek(0x3C)
        binary.seek(int.from_bytes(binary.read(4), "little"))
        require(binary.read(4) == b"PE\0\0", f"Invalid PE signature: {path}")
        machine = int.from_bytes(binary.read(2), "little")
    arch = {0x8664: "x64", 0xAA64: "arm64"}.get(machine)
    require(arch, f"Unsupported PE architecture: {path}")
    return arch


def sign(path):
    cert = setting("DESK_CERT_SHA1")
    server = setting("DESK_TIMESTAMP_URL")
    require(re.fullmatch("[a-fA-F0-9]{40}", cert) and server.startswith("https://"),
            "Expected a certificate thumbprint and HTTPS timestamp server")
    run("signtool", "sign", "/sha1", cert, "/fd", "SHA256",
        "/tr", server, "/td", "SHA256", path)
    run("signtool", "verify", "/pa", "/all", path)


def digests(root):
    return Counter(hashlib.sha256(path.read_bytes()).digest()
                   for path in root.rglob("*") if path.is_file())


def build(args, work, name):
    major, minor, patch = map(int, args.version.split("."))
    require(major <= 255 and minor <= 255 and patch <= 65535, "Invalid MSI version")
    payload = work / "payload"
    bundle = payload / "bundle"
    agent = payload / "desk-agent.exe"
    copy_bundle(args.app, bundle)
    verify_vpx_notice(bundle / "libvpx.txt")
    copy_file(args.agent, agent)
    # WiX installs the service binary beside desk-app.exe using its own component.
    embedded = bundle / agent.name
    if embedded.exists():
        require(not embedded.is_symlink() and embedded.read_bytes() == agent.read_bytes(),
                "Bundled and separate desk-agent.exe must match")
        embedded.unlink()
    require((bundle / "desk_ffi.dll").is_file(), "Expected a bundle with desk_ffi.dll")
    arch = architecture(bundle / "desk-app.exe")
    for path in payload.rglob("*"):
        if path.suffix.lower() in (".exe", ".dll") and path.is_file():
            require(architecture(path) == arch, f"Mixed architectures: {path}")
            if args.release:
                sign(path)
    msi = work / f"{name}-windows-{arch}.msi"
    run("wix", "build", HERE / "windows/desk.wxs", "-arch", arch,
        "-ext", "WixToolset.Util.wixext", "-d", f"Version={args.version}",
        "-d", f"Bundle={bundle}", "-d", f"Agent={agent}", "-o", msi)
    unpacked = work / "extracted"
    run("wix", "msi", "decompile", msi, "-x", unpacked, "-o", work / "check.wxs")
    require(not (digests(payload) - digests(unpacked)), "Incomplete MSI payload")
    if args.release:
        sign(msi)
    return [msi]
