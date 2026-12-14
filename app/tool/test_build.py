import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import build


class BuildTests(unittest.TestCase):
    def test_product_locations(self):
        self.assertEqual(build.product_path("macos", "arm64").name, "desk-app.app")
        self.assertEqual(build.product_path("linux", "x86_64"), build.APP / "build/linux/x64/release/bundle")
        self.assertEqual(build.product_path("windows", "AMD64"), build.APP / "build/windows/x64/runner/Release")
        with self.assertRaises(ValueError):
            build.product_path("linux", "armv7l")

    def test_macos_signing_identity_defaults_to_ad_hoc(self):
        # An ad-hoc signature changes with every build, so macOS asks again for
        # screen recording, accessibility and keychain access. A fixed identity
        # keeps those grants across local updates.
        with patch.dict(os.environ, {}, clear=True):
            self.assertEqual(build.signing_identity(), "-")
        with patch.dict(os.environ, {"DESK_CODESIGN_IDENTITY": " "}, clear=True):
            self.assertEqual(build.signing_identity(), "-")
        with patch.dict(os.environ, {"DESK_CODESIGN_IDENTITY": "ABCDEF0123"}, clear=True):
            self.assertEqual(build.signing_identity(), "ABCDEF0123")

    def test_linux_bundle_receives_ffi_and_icon(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "lib").mkdir()
            (root / "data").mkdir()
            rust = root / "rust"
            rust.mkdir()
            (rust / "desk-agent").write_bytes(b"companion")
            (rust / "libdesk_ffi.so").write_bytes(b"fixture")
            build.embed("linux", root, rust)
            self.assertEqual((root / "desk-agent").read_bytes(), b"companion")
            self.assertEqual((root / "lib/libdesk_ffi.so").read_bytes(), b"fixture")
            self.assertEqual((root / "data/desk.png").read_bytes()[:4], b"\x89PNG")

    def test_windows_bundle_includes_companion(self):
        with tempfile.TemporaryDirectory() as temp:
            rust = Path(temp)
            bundle = rust / "bundle"
            bundle.mkdir()
            (rust / "desk_ffi.dll").write_bytes(b"fixture")
            (rust / "desk-agent.exe").write_bytes(b"companion")
            build.embed("windows", bundle, rust)
            self.assertEqual((bundle / "desk-agent.exe").read_bytes(), b"companion")

    def test_vpx_dependency(self):
        self.assertEqual(build.vpx_path("name:\n\t/path with spaces/libvpx.12.dylib (compatibility version 1)"),
                         Path("/path with spaces/libvpx.12.dylib"))
        with self.assertRaises(ValueError):
            build.vpx_path("no dynamic dependency")


if __name__ == "__main__":
    unittest.main()
