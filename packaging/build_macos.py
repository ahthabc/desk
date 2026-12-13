"""Prepare a fixed-location app and its launchd jobs in one macOS product."""
import plistlib
import re
from package import HERE, copy_bundle, copy_file, output, require, run, setting, verify_vpx_notice

APP = "Applications/desk-app.app"
AGENT = APP + "/Contents/Helpers/desk-agent"
ENTITLEMENTS = HERE.parent / "app/macos/Runner/Release.entitlements"


def plist(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(plistlib.dumps(data))
    path.chmod(0o644)


def launch_jobs(root):
    for kind, label, command in (("Daemons", "com.desk.agent", "service"),
                                 ("Agents", "com.desk.worker", "worker")):
        job = dict(Label=label, ProgramArguments=["/" + AGENT, command],
                   RunAtLoad=True, KeepAlive=True, ThrottleInterval=10)
        if command == "worker":
            job["LimitLoadToSessionType"] = "Aqua"
        plist(root / f"Library/Launch{kind}/{label}.plist", job)


def vpx_link(path):
    libraries = output("otool", "-L", path).splitlines()[1:]
    links = {line.strip().split(" (compatibility")[0] for line in libraries
             if re.search(r"/libvpx[.\d]*\.dylib ", line)}
    require(len(links) == 1, f"Expected one libvpx dependency in {path}")
    return links.pop()


def sign_app(app, agent, identity):
    flags = ["--force", "--sign", identity]
    if identity != "-":
        flags += ["--options", "runtime", "--timestamp"]
    # Work from inner libraries outwards so outer signatures seal the final bytes.
    frameworks = app / "Contents/Frameworks"
    embedded = [p for p in frameworks.rglob("*") if not p.is_symlink()
                and p.suffix in (".framework", ".dylib", ".bundle", ".xpc", ".app")]
    for path in sorted(embedded, key=lambda p: len(p.parts), reverse=True):
        if path.suffix == ".bundle" and not (path / "Contents/MacOS").is_dir():
            continue
        run("codesign", *flags, path)
    run("codesign", *flags, "--identifier", "com.desk.agent", agent)
    run("codesign", *flags, "--entitlements", ENTITLEMENTS, app)
    run("codesign", "--verify", "--deep", "--strict", app)


def build(args, work, name):
    if args.release:
        app_id = setting("DESK_APPLICATION_IDENTITY")
        installer_id = setting("DESK_INSTALLER_IDENTITY")
        profile = setting("DESK_NOTARY_PROFILE")
        require(app_id.startswith("Developer ID Application: ") and
                installer_id.startswith("Developer ID Installer: ") and
                app_id.split(": ", 1)[1] == installer_id.split(": ", 1)[1],
                "Use matching Developer ID Application and Installer identities")
    root = work / "root"
    app = root / APP
    agent = root / AGENT
    copy_bundle(args.app, app)
    copy_file(args.agent, agent, 0o755)
    launch_jobs(root)
    old = vpx_link(agent)
    library = old.split("/")[-1]
    frameworks = app / "Contents/Frameworks"
    require((frameworks / library).is_file() and
            vpx_link(frameworks / "libdesk_ffi.dylib") == "@loader_path/" + library,
            f"Agent and FFI must use the same bundled {library}")
    link = "@loader_path/../Frameworks/" + library
    run("install_name_tool", "-change", old, link, agent)
    arch = output("lipo", "-archs", agent).split()
    for path in (app / "Contents/MacOS/desk-app", frameworks / library,
                 frameworks / "libdesk_ffi.dylib"):
        run("lipo", path, "-verify_arch", *arch)
    sign_app(app, agent, app_id if args.release else "-")

    component = work / "client.pkg"
    manifest = work / "components.plist"
    run("pkgbuild", "--analyze", "--root", root, manifest)
    bundles = plistlib.loads(manifest.read_bytes())
    for bundle in bundles:
        bundle.update(BundleIsRelocatable=False, BundleOverwriteAction="upgrade")
    plist(manifest, bundles)
    run("pkgbuild", "--root", root, "--component-plist", manifest,
        "--ownership", "recommended", "--identifier", "com.desk.client",
        "--version", args.version, "--scripts", HERE / "macos/scripts", component)
    requirements = work / "requirements.plist"
    plist(requirements, {"os": ["14.0"], "arch": arch})
    distribution = work / "distribution.xml"
    run("productbuild", "--synthesize", "--product", requirements,
        "--package", component, distribution)
    pkg = work / f"{name}-macos-{'-'.join(arch)}.pkg"
    signature = ["--sign", installer_id, "--timestamp"] if args.release else []
    run("productbuild", "--distribution", distribution, "--package-path", work,
        *signature, pkg)
    expanded = work / "expanded"
    run("pkgutil", "--expand-full", pkg, expanded)
    payload = expanded / "client.pkg/Payload"
    verify_vpx_notice(payload / APP / "Contents/Resources/libvpx.txt")
    require(vpx_link(payload / AGENT) == link, "Agent dependency mismatch")
    run("codesign", "--verify", "--deep", "--strict", payload / APP)
    for job in ("LaunchDaemons/com.desk.agent", "LaunchAgents/com.desk.worker"):
        run("plutil", "-lint", payload / f"Library/{job}.plist")
    if args.release:
        run("pkgutil", "--check-signature", pkg)
        run("xcrun", "notarytool", "submit", pkg, "--keychain-profile", profile, "--wait")
        run("xcrun", "stapler", "staple", pkg)
        run("xcrun", "stapler", "validate", pkg)
        run("spctl", "--assess", "--type", "install", pkg)
    return [pkg]
