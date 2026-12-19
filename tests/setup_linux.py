"""Linux integration checks using a trusted local public package."""
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
PACKAGES, _, VERSION = runpy.run_path(str(ROOT / "packaging/setup_linux.py"))["EDITIONS"]["public"]


class SetupTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        base = Path(temp.name)
        self.home = base / "desktop user"
        self.home.mkdir()
        self.binary = self.home / ".local/bin/mkvcraft"
        self.script = base / "MKVCraft/packaging/setup_linux.py"
        self.script.parent.mkdir(parents=True)
        shutil.copyfile(ROOT / "packaging/setup_linux.py", self.script)
        folder = base / "MKVCraft/installers/Linux"
        folder.mkdir(parents=True)
        self.manifest = folder / "SHA256SUMS"
        self.deb = folder / f"mkvcraft_{VERSION}-1_amd64.deb"
        self.packages = PACKAGES if (PACKAGES / self.deb.name).is_file() else PACKAGES / VERSION
        for target in (self.manifest, self.deb):
            shutil.copyfile(self.packages / target.name, target)

    def setup_app(self, *args, error=None):
        result = subprocess.run([sys.executable, self.script, *args], cwd=self.home,
                                env=dict(os.environ, HOME=str(self.home)),
                                capture_output=True, text=True, timeout=120)
        if error:
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(error, result.stderr)
        else:
            self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout

    def test_check_and_install_twice(self):
        report = self.setup_app("--edition", "public", "--check")
        self.assertIn("public read benchmark passed", report)
        self.assertFalse(self.binary.exists())
        self.setup_app("--edition", "public", "--install")
        self.assertTrue(os.access(self.binary, os.X_OK))
        inode = self.binary.stat().st_ino
        self.setup_app("--edition", "public", "--install")
        self.assertEqual(self.binary.stat().st_ino, inode)
        launcher = self.home / ".local/share/applications/mkvcraft.desktop"
        self.assertIn(f'Exec="{self.binary}"', launcher.read_text(encoding="utf-8"))

    @unittest.skipUnless(shutil.which("rpm"), "rpm is unavailable")
    def test_rpm_header_and_payload_sha256(self):
        rpm = self.packages / f"mkvcraft-{VERSION}-1.x86_64.rpm"
        if not rpm.is_file():
            self.skipTest("No RPM in this DEB-only transfer")
        result = subprocess.run(["rpm", "-Kv", rpm], timeout=30, capture_output=True,
                                text=True, env=dict(os.environ, LC_ALL="C"))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Header SHA256 digest: OK", result.stdout)
        self.assertIn("Payload SHA256 digest: OK", result.stdout)

    def test_requires_explicit_version(self):
        self.setup_app("--edition", "public", "--v0417", error="0.4.17")
        self.setup_app("--edition", "public", "--v048", error="0.4.8")
        self.setup_app("--edition", "public", "--v047", error="0.4.7")
        self.setup_app("--edition", "public", "--v046", error="0.4.6")
        self.setup_app("--edition", "public", "--v045", error="0.4.5")
        self.setup_app("--edition", "public", "--v044", error="0.4.4")
        self.setup_app("--edition", "public", "--v043", error="0.4.3")
        self.setup_app("--edition", "public", "--v042", error="0.4.2")
        self.setup_app("--edition", "public", "--v041", error="0.4.1")
        self.setup_app("--edition", "public", "--previous", error="0.4.0")
        self.setup_app("--edition", "public", "--legacy", error="0.3.0")
        self.assertFalse(self.binary.exists())

    def test_missing_personal_leaves_public_uninstalled(self):
        self.setup_app("--install", error="Need ")
        self.assertFalse(self.binary.exists())

    def test_duplicate_and_changed_package(self):
        data = self.manifest.read_bytes()
        self.manifest.write_bytes(data * 2)
        self.setup_app("--edition", "public", "--install", error="checksum")
        self.manifest.write_bytes(data)
        with self.deb.open("ab") as package:
            package.write(b"x")
        self.setup_app("--edition", "public", "--install", error="checksum")
        self.assertFalse(self.binary.exists())

    def test_conflict_and_redirect(self):
        dest = self.home / ".local/share/applications/mkvcraft.desktop"
        dest.parent.mkdir(parents=True)
        dest.write_bytes(b"keep")
        self.setup_app("--edition", "public", "--install", error="Conflicting file")
        self.assertEqual(dest.read_bytes(), b"keep")
        self.assertFalse(self.binary.exists())
        dest.unlink()
        dest.symlink_to(self.home / "elsewhere")
        self.setup_app("--edition", "public", "--install", error="Unsafe destination")
        self.assertFalse(self.binary.exists())
        self.assertFalse((self.home / "elsewhere").exists())


if __name__ == "__main__":
    unittest.main()
