#!/usr/bin/env python3
"""Build and inspect installers without installing or enrolling anything."""
import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent


def run(*args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def output(*args, **kwargs):
    return subprocess.check_output(args, text=True, **kwargs).strip()


def require(condition, message):
    if not condition:
        raise ValueError(message)


def verify_vpx_notice(path):
    # Upstream libvpx v1.12.0 and v1.17.0: LICENSE followed by PATENTS.
    digest = "8c07db8c6f041dabebdf98f4daa11d919f511bff9d7c526a4bccb371239d296d"
    require(path.is_file() and
            hashlib.sha256(path.read_bytes().replace(b"\r\n", b"\n")).hexdigest() == digest,
            f"Missing or unexpected libvpx LICENSE and PATENTS in {path}. Rebuild the app bundle.")


def setting(name):
    value = os.environ.get(name, "").strip()
    require(value, f"Release builds require {name}")
    return value


def copy_file(src, dest, mode=0o644):
    dest.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(src, dest)
    dest.chmod(mode)


def copy_bundle(src, dest):
    # Never dereference external links, or inherit writable/setuid permissions.
    for path in src.rglob("*"):
        if path.is_symlink():
            require(not Path(os.readlink(path)).is_absolute()
                    and src in path.resolve(strict=True).parents,
                    f"Non-portable symlink in bundle: {path}")
    shutil.copytree(src, dest, symlinks=True, copy_function=shutil.copy)
    for path in [dest, *dest.rglob("*")]:
        if not path.is_symlink():
            path.chmod(0o755 if path.is_dir() or path.stat().st_mode & 0o111 else 0o644)


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("target", choices=("macos", "windows", "linux"))
    for name in ("app", "agent", "out"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--format", choices=("both", "deb", "rpm"), default="both", help="Linux only")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--development", action="store_true", help="Local testing only")
    mode.add_argument("--release", action="store_true", help="Sign Windows or sign and notarize macOS")
    args = parser.parse_args(argv)
    if args.target != "linux" and args.format != "both":
        parser.error("--format only applies to Linux")
    if not re.fullmatch(r"(?:0|[1-9]\d*)(?:\.(?:0|[1-9]\d*)){2}", args.version, re.ASCII):
        parser.error("Expected a three-part numeric version, e.g. 1.2.3")
    args.app = args.app.resolve()
    args.agent = args.agent.resolve()
    args.out = args.out.resolve()
    require(args.app.is_dir() and args.agent.is_file(), "Expected an app directory and agent binary")
    require(args.out != args.app and args.app not in args.out.parents, "Output must be outside the app")
    return args


def main(argv):
    args = parse_args(argv)
    host = {"macos": "darwin", "windows": "win32", "linux": "linux"}[args.target]
    require(sys.platform == host, f"Build this installer on {args.target}")
    if args.target == "macos":
        from build_macos import build
    elif args.target == "linux":
        from build_linux import build
    else:
        from build_windows import build
    args.out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.out) as temp:
        name = f"desk-{args.version}" + ("-dev" if args.development else "")
        for package in build(args, Path(temp), name):
            print(package.replace(args.out / package.name))


if __name__ == "__main__":
    try:
        os.umask(0o022)  # Installed directories must be traversable by ordinary users.
        main(sys.argv[1:])
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
