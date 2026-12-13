import tempfile
import unittest
from pathlib import Path

import build


class BuildTests(unittest.TestCase):
    def test_product_locations(self):
        self.assertEqual(build.product_path("macos", "arm64").name, "desk-app.app")
        self.assertTrue(str(build.product_path("linux", "x86_64")).endswith("linux/x64/release/bundle"))
        self.assertTrue(str(build.product_path("windows", "AMD64")).endswith("windows/x64/runner/Release"))
        with self.assertRaises(ValueError):
            build.product_path("linux", "armv7l")

    def test_linux_bundle_receives_ffi_and_icon(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "lib").mkdir()
            (root / "data").mkdir()
            (root / "libdesk_ffi.so").write_bytes(b"fixture")
            build.embed("linux", root, root)
            self.assertEqual((root / "lib/libdesk_ffi.so").read_bytes(), b"fixture")
            self.assertEqual((root / "data/desk.png").read_bytes()[:4], b"\x89PNG")

    def test_vpx_dependency(self):
        self.assertEqual(build.vpx_path("name:\n\t/path with spaces/libvpx.12.dylib (compatibility version 1)"),
                         Path("/path with spaces/libvpx.12.dylib"))
        with self.assertRaises(ValueError):
            build.vpx_path("no dynamic dependency")


if __name__ == "__main__":
    unittest.main()
