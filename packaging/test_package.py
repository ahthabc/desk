"""Run with python3 -B packaging/test_package.py. Never executes installer scripts."""
import contextlib
import io
import os
from pathlib import Path
import plistlib
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch
from xml.etree import ElementTree

import build_linux
import build_macos
import build_windows
from package import HERE, copy_bundle, copy_file, output, parse_args, run, verify_vpx_notice

NOTICE = HERE.parent / "app/licenses/libvpx.txt"


class PackageTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.app = self.root / "desk-app.app"
        self.app.mkdir()
        self.agent = self.root / "desk-agent"
        self.agent.touch()
        self.out = self.root / "build dir"
        self.args = ["--app", str(self.app), "--agent", str(self.agent),
                     "--out", str(self.out), "--version", "0.1.0"]

    def test_libvpx_notice(self):
        verify_vpx_notice(NOTICE)
        old = self.app / "libvpx.txt"
        old.write_bytes(NOTICE.read_bytes().split(b"Additional IP Rights Grant")[0])
        with self.assertRaisesRegex(ValueError, "libvpx"):
            verify_vpx_notice(old)

    def test_explicit_mode(self):
        for flags in ([], ["--rel"], ["--release", "--development"],
                      ["--development", "--version", "1.2.3\n%post"]):
            with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
                parse_args(["linux", *self.args, *flags])

    def test_missing_credentials(self):
        with patch.dict(os.environ, {}, clear=True):
            with self.assertRaisesRegex(ValueError, "DESK_APPLICATION_IDENTITY"):
                build_macos.build(parse_args(["macos", *self.args, "--release"]), self.out, "test")
            with self.assertRaisesRegex(ValueError, "DESK_CERT_SHA1"):
                build_windows.sign(self.agent)

    @unittest.skipIf(os.name == "nt", "Unix symlinks")
    def test_bundle_links(self):
        (self.app / "bad").symlink_to("../desk-agent")
        with self.assertRaisesRegex(ValueError, "symlink"):
            copy_bundle(self.app, self.out)

    def test_deb_staging_on_case_insensitive_volume(self):
        # Docker bind mounts can inherit a case-insensitive host filesystem.
        def resolve(tool, *args, **kwargs):
            if tool == "dpkg-shlibdeps":
                source = self.app / "debian"
                self.assertTrue((source / "control").is_file())
                self.assertNotIn("DEBIAN", [item.name for item in self.app.iterdir()])
                return "shlibs:Depends=libvpx7"
            return "arm64"

        with patch.object(build_linux, "output", resolve), patch.object(build_linux, "run"):
            build_linux.make_deb(self.app, "0.1.0", "desk")
        self.assertEqual([item.name for item in self.app.iterdir()], ["DEBIAN"])
        self.assertIn("libvpx7", (self.app / "DEBIAN/control").read_text())

    def test_launchd(self):
        build_macos.launch_jobs(self.root)
        jobs = {path.stem: plistlib.loads(path.read_bytes())
                for path in self.root.glob("Library/*/*.plist")}
        self.assertEqual(set(jobs), {"com.desk.agent", "com.desk.worker"})
        self.assertEqual(jobs["com.desk.worker"]["LimitLoadToSessionType"], "Aqua")
        for label, mode in [("com.desk.agent", "service"), ("com.desk.worker", "worker")]:
            self.assertEqual(jobs[label]["ProgramArguments"], ["/" + build_macos.AGENT, mode])
            self.assertTrue(jobs[label]["KeepAlive"])

    def test_windows_service(self):
        xml = ElementTree.parse(HERE / "windows/desk.wxs")
        service, = xml.findall(".//{*}ServiceInstall")
        self.assertEqual(service.get("Name"), "DeskAgent")
        self.assertEqual(service.get("Arguments"), "service")
        self.assertEqual(service.get("Start"), "auto")
        self.assertEqual(service.find("{*}ServiceConfig").get("FirstFailureActionType"), "restart")
        self.assertEqual(xml.find(".//{*}ServiceControl").get("Remove"), "uninstall")

    def test_windows_upgrade(self):
        # Packages are rebuilt at the same version all the time. Each one must
        # replace what is installed: stacked beside it, an equal-version
        # desk-app.exe would be kept, and it registers the plugins of its build.
        upgrade = ElementTree.parse(HERE / "windows/desk.wxs").find(".//{*}MajorUpgrade")
        self.assertEqual(upgrade.get("AllowSameVersionUpgrades"), "yes")
        self.assertTrue(upgrade.get("DowngradeErrorMessage"))

    @unittest.skipUnless(sys.platform == "win32", "Windows only")
    def test_msi(self):
        # Run in an x64 or ARM64 Visual Studio developer shell.
        src = self.root / "fixture.c"
        src.write_text("int main(void){return 0;}\n")
        run("cl", "/nologo", src, "/Fe:desk-app.exe", cwd=self.app)
        run("cl", "/nologo", "/LD", src, "/Fe:desk_ffi.dll", cwd=self.app)
        (self.app / "fixture.obj").unlink()
        shutil.copy(self.app / "desk-app.exe", self.agent)
        shutil.copy(self.agent, self.app / "desk-agent.exe")
        (self.app / "data").mkdir()
        (self.app / "data/sample").write_bytes(b"test")
        copy_file(NOTICE, self.app / "libvpx.txt")
        run(sys.executable, HERE / "package.py", "windows", *self.args, "--development")
        self.assertEqual(len(list(self.out.glob("*.msi"))), 1)

    def test_systemd(self):
        for unit, mode, target in (("desk-agent", "service", "multi-user"),
                                   ("desk-worker", "worker", "graphical-session")):
            text = (HERE / f"linux/{unit}.service").read_text()
            self.assertIn(f"ExecStart=/usr/bin/desk-agent {mode}\n", text)
            self.assertIn(f"WantedBy={target}.target", text)
            self.assertIn("Restart=on-failure", text)

    def compile(self, dest, *args):
        dest.parent.mkdir(parents=True, exist_ok=True)
        src = self.root / "fixture.c"
        src.write_text("int main(void){return 0;}\n")
        run("cc", "-o", dest, src, *args)

    @unittest.skipUnless(sys.platform == "linux", "Linux only")
    def test_deb_and_rpm(self):
        self.compile(self.agent, "-Wl,--no-as-needed", "-lvpx")
        shutil.copy(self.agent, self.app / "desk-app")
        (self.app / "data").mkdir()
        shutil.copy(HERE.parent / "app/assets/desk.png", self.app / "data/desk.png")
        copy_file(NOTICE, self.app / "data/libvpx.txt")
        self.compile(self.app / "lib/libdesk_ffi.so", "-shared", "-fPIC")
        run("desktop-file-validate", HERE / "linux/desk-app.desktop")
        run(sys.executable, HERE / "package.py", "linux", *self.args, "--development")
        deb, = self.out.glob("*.deb")
        rpm, = self.out.glob("*.rpm")
        self.assertIn("fonts-wqy-microhei", output("dpkg-deb", "-f", deb, "Depends"))
        self.assertIn("font(:lang=zh-cn)", output("rpm", "-qpR", rpm))
        self.assertIn("libvpx", output("dpkg-deb", "-f", deb, "Depends"))
        self.assertIn("libvpx.so", output("rpm", "-qpR", rpm))
        run("dpkg-deb", "--control", deb, self.root / "control")
        run("dpkg-deb", "--extract", deb, self.root / "deb")
        self.assertEqual((self.root / "deb/usr/lib/desk/desk-agent").read_bytes(), self.agent.read_bytes())
        for scripts in ((self.root / "control/postinst").read_text(), output("rpm", "-qp", "--scripts", rpm)):
            self.assertIn("systemctl --global enable desk-worker.service", scripts)
            self.assertNotIn("enroll", scripts)

    @unittest.skipUnless(sys.platform == "darwin", "macOS only")
    def test_pkg(self):
        contents = self.app / "Contents"
        copy_file(NOTICE, contents / "Resources/libvpx.txt")
        self.compile(contents / "MacOS/desk-app")
        props = dict(CFBundleIdentifier="com.desk.app", CFBundleName="Desk",
                     CFBundlePackageType="APPL", CFBundleExecutable="desk-app",
                     CFBundleVersion="1", CFBundleShortVersionString="0.1.0")
        build_macos.plist(contents / "Info.plist", props)
        lib = contents / "Frameworks/libvpx.12.dylib"
        self.compile(lib, "-dynamiclib", "-install_name", str(lib))
        self.compile(self.agent, lib)
        ffi = contents / "Frameworks/libdesk_ffi.dylib"
        self.compile(ffi, "-dynamiclib", lib)
        run("install_name_tool", "-change", lib, "@loader_path/" + lib.name, ffi)
        run(sys.executable, HERE / "package.py", "macos", *self.args, "--development")
        pkg, = self.out.glob("*.pkg")
        expanded = self.root / "unpacked"
        run("pkgutil", "--expand-full", pkg, expanded)
        self.assertEqual(build_macos.vpx_link(self.agent), str(lib))
        self.assertFalse((contents / "Helpers/desk-agent").exists())
        self.assertIn('min="14.0"', (expanded / "Distribution").read_text())
        self.assertNotIn("enroll", (expanded / "client.pkg/Scripts/postinstall").read_text())


if __name__ == "__main__":
    unittest.main()
