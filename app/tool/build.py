"""Build a host-native Flutter bundle and embed the Desk controller library."""
import argparse
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys

APP = Path(__file__).resolve().parents[1]
ROOT = APP.parent
CORE = ROOT / "core"
VERSION = re.search(r"^version: (\d+\.\d+\.\d+)", (APP / "pubspec.yaml").read_text(encoding="utf-8"), re.M)[1]


def run(*args, cwd=ROOT):
    subprocess.run(args, cwd=cwd, check=True)


def product_path(target, machine):
    arch = {"amd64": "x64", "x86_64": "x64", "arm64": "arm64", "aarch64": "arm64"}.get(machine.lower())
    if not arch:
        raise ValueError("Use a supported 64-bit desktop SDK")
    return APP / "build" / target / {
        "macos": "Build/Products/Release/desk-app.app",
        "windows": f"{arch}/runner/Release",
        "linux": f"{arch}/release/bundle",
    }[target]


def vpx_path(links):
    matches = re.findall(r"^\s+(/.*?/libvpx[.\d]*\.dylib) \(compatibility", links, re.M)
    if len(matches) != 1:
        raise ValueError("Expected a dynamically linked libvpx with an absolute install name")
    return Path(matches[0])


def signing_identity():
    # "-" is ad-hoc. macOS then identifies the app by its exact code hash and
    # asks for every permission again after each build. Set a certificate
    # name or hash to keep the grants across local updates.
    return os.environ.get("DESK_CODESIGN_IDENTITY", "").strip() or "-"


def embed(target, bundle, rust):
    identity = signing_identity()
    if target == "macos":
        frameworks = bundle / "Contents/Frameworks"
        ffi = frameworks / "libdesk_ffi.dylib"
        shutil.copy(rust / ffi.name, ffi)
        vpx = vpx_path(subprocess.check_output(["otool", "-L", ffi], text=True))
        library = frameworks / vpx.name
        shutil.copy(vpx, library)
        agent = bundle / "Contents/Helpers/desk-agent"
        agent.parent.mkdir(exist_ok=True)
        shutil.copy(rust / agent.name, agent)
        agent.chmod(0o755)
        run("install_name_tool", "-change", vpx, "@loader_path/../Frameworks/" + library.name, agent)
        run("codesign", "--force", "--sign", identity, "--identifier", "com.desk.agent", agent)
        for path in (ffi, library):
            path.chmod(0o755)
            run("install_name_tool", "-id", "@rpath/" + path.name, path)
        run("install_name_tool", "-change", vpx, "@loader_path/" + library.name, ffi)
        notices = bundle / "Contents/Resources"
        for path in (library, ffi):
            run("codesign", "--force", "--sign", identity, path)
        shutil.copy(APP / "licenses/libvpx.txt", notices)
        run("codesign", "--force", "--sign", identity, "--entitlements",
            APP / "macos/Runner/Release.entitlements", bundle)
        run("codesign", "--verify", "--strict", "--deep", bundle)
    elif target == "linux":
        shutil.copy(rust / "desk-agent", bundle)
        shutil.copy(rust / "libdesk_ffi.so", bundle / "lib")
        shutil.copy(APP / "assets/desk.png", bundle / "data")
        shutil.copy(APP / "licenses/libvpx.txt", bundle / "data")
    elif target == "windows":
        shutil.copy(rust / "desk-agent.exe", bundle)
        shutil.copy(rust / "desk_ffi.dll", bundle)
        shutil.copy(APP / "licenses/libvpx.txt", bundle)
    else:
        raise ValueError("Unsupported platform")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", choices=("development", "release"))
    parser.add_argument("--format", choices=("deb", "rpm", "both"), default="both")
    parser.add_argument("--out", type=Path, default=APP / "build/installers")
    args = parser.parse_args()
    target = {"darwin": "macos", "linux": "linux", "win32": "windows"}[sys.platform]
    flutter = shutil.which("flutter")
    if not flutter:
        raise ValueError("Add Flutter to PATH")
    bundle = product_path(target, platform.machine())
    rust = (CORE / os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "release"
    agent = rust / ("desk-agent.exe" if target == "windows" else "desk-agent")
    run("cargo", "build", "--release", "--locked", "-p", "desk-agent", "-p", "desk-ffi", cwd=CORE)
    run(flutter, "pub", "get", "--enforce-lockfile", cwd=APP)
    run(flutter, "build", target, "--release", "--no-pub", cwd=APP)
    embed(target, bundle, rust)
    print(bundle)
    if args.package:
        run(sys.executable, "-B", ROOT / "packaging/package.py", target, "--app", bundle,
            "--agent", agent, "--version", VERSION, "--out", args.out.resolve(),
            "--format", args.format, "--" + args.package)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
