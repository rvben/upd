"""Exercise the release graph and the native macOS package input."""
from pathlib import Path
import re
import subprocess
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[2]


class ReleaseBuild(unittest.TestCase):
    def test_builds_overlap_tests_but_publication_waits(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
        jobs = dict(re.findall(r"^  ([\w-]+):\n((?:    .*\n|\n)+)", workflow.split("\njobs:\n")[1], re.M))
        for name in ("test", "build", "sdist"):
            self.assertIn("    needs: metadata\n", jobs[name])
        for name in ("container-platform", "container", "release"):
            needs = re.search(r"^    needs: \[(.+)\]$", jobs[name], re.M)[1].split(", ")
            self.assertIn("test", needs, name)
            self.assertNotIn("always()", jobs[name])
        self.assertIn("    needs: [metadata, release]", jobs["synchronize-release-pins"])
        build = jobs["build"]
        self.assertIn("RELEASE_TAG: ${{ needs.metadata.outputs.tag }}", build.split("    steps:")[0])
        package = build.index("make macos-release-binary")
        self.assertLess(build.index("maturin build"), package)
        self.assertLess(package, build.index("- name: Create release archives"))
        self.assertIn("TARGET: ${{ matrix.target }}", build[build.index("- name: Build binary"):package])
        for name in ("test", "build", "sdist", "container-platform", "release"):
            self.assertIn("ref: ${{ needs.metadata.outputs.release-commit }}", jobs[name])

    def test_macos_release_uses_only_the_matching_executable(self):
        with tempfile.TemporaryDirectory() as work:
            (Path(work) / "scripts").symlink_to(ROOT / "scripts", target_is_directory=True)
            (Path(work) / ".mise.toml").symlink_to(ROOT / ".mise.toml")
            wheels = Path(work) / "target/wheels"
            wheels.mkdir(parents=True)
            out = Path(work) / "target/aarch64-apple-darwin/release/upd"

            def build():
                return subprocess.run(
                    ["make", "-f", str(ROOT / "Makefile"), "macos-release-binary",
                     "TARGET=aarch64-apple-darwin", "RELEASE_TAG=v1.2.3"],
                    cwd=work, capture_output=True, text=True,
                )

            def write_wheel(arch, member):
                file = wheels / f"upd-1.2.3-py3-none-macosx_11_0_{arch}.whl"
                with zipfile.ZipFile(file, "w") as archive:
                    archive.writestr(f"upd-1.2.3.data/scripts/{member}", b"payload")
                    archive.writestr("upd-1.2.3.data/scripts/upd-cli", b"alias")
                return file

            self.assertNotEqual(build().returncode, 0)
            write_wheel("x86_64", "upd")
            self.assertNotEqual(build().returncode, 0)
            bad = write_wheel("arm64", "other")
            self.assertNotEqual(build().returncode, 0)
            self.assertFalse(out.exists())
            bad.unlink()
            write_wheel("arm64", "upd")
            result = build()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(out.read_bytes(), b"payload")
            self.assertTrue(out.stat().st_mode & 0o111)
