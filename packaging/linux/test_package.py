"""Synthetic native package regression check; never launches Serein or installs it."""

from pathlib import Path
import argparse
import shutil
import tempfile
import unittest

import package as packaging

FORMAT = "dir"
ARTIFACTS = None


class NativePackageTest(unittest.TestCase):
    def test_package_allowlist_and_corrupt_archive_detection(self):
        with tempfile.TemporaryDirectory(prefix="serein-linux-test-") as directory:
            root = Path(directory)
            staged = root / "staged"
            staged.mkdir()
            shutil.copyfile("/bin/true", staged / "serein")
            for name in ["README.md", "LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md"]:
                (staged / name).write_text("synthetic package fixture\n")
            (staged / "docs").mkdir()
            for source in Path("docs").glob("*.md"):
                (staged / "docs" / source.name).write_text("synthetic documentation\n")
            (staged / "licenses").mkdir()
            for name in ["NotoSansCJK-LICENSE.txt", "NotoSansArabic-OFL.txt", "NotoSansMath-OFL.txt", "NotoSansSymbols2-OFL.txt", "Inter-OFL.txt",
                         "Bangers-OFL.txt", "BioRhyme-OFL.txt", "CherryBombOne-OFL.txt", "Chicle-OFL.txt",
                         "Compagnon-OFL.txt", "MuseoModerno-OFL.txt", "PixelifySans-OFL.txt", "Ribes-OFL.txt",
                         "Sinistre-OFL.txt", "ZillaSlab-OFL.txt", "PlaypenSans-OFL.txt", "Orbitron-OFL.txt",
                         "NewRocker-OFL.txt", "Kalam-OFL.txt",
                         "Twemoji-CC-BY-4.0.txt", "Unicode-LICENSE.txt", "Phosphor-Icons-MIT.txt", "Simple-Icons-CC0.txt"]:
                (staged / "licenses" / name).write_text("synthetic license\n")
            for name in ["licenses/files", "licenses/notifications", "licenses/login",
                         "licenses/voice", "licenses/audio", "licenses/dependencies", "source/hpke-rs"]:
                source = Path("vendor/hpke-rs") if name.startswith("source/") else Path("assets") / name
                shutil.copytree(source, staged / name)
                (staged / name / "stale-nested.log").write_text("synthetic private marker\n")
            # Simulate a dirty dist directory: none of these belong to the archive.
            (staged / "voice").mkdir()
            (staged / "voice/stale.pkg").write_text("old package")
            (staged / "debug.log").write_text("synthetic private marker")
            (staged / "docs/stale.log").write_text("synthetic private marker")
            (staged / "previous.pkg").write_text("old package")
            packaging.native_package(staged, "0.1.0-test", FORMAT)
            if FORMAT == "arch":
                artifact, = staged.glob("*.pkg.tar.*")
                metadata = packaging.output("bsdtar", "-xOf", str(artifact), ".PKGINFO")
                self.assertIn("depend = gst-plugins-good", metadata.splitlines())
                self.assertIn("depend = gst-plugins-bad-libs", metadata.splitlines())
                # /bin/true links libc; the builder's installed glibc version is not an ABI floor.
                self.assertIn("depend = glibc", metadata.splitlines())
                self.assertNotIn("depend = glibc>=", metadata)
                self.assertIn("optdepend = kwallet:", metadata)
                self.assertIn("optdepend = gst-plugin-va:", metadata)
                self.assertNotIn("gnome-keyring", metadata)
                self.assertNotIn("optdepend = gst-plugins-bad:", metadata)
                version = next(line.removeprefix("pkgver = ") for line in metadata.splitlines()
                               if line.startswith("pkgver = "))
                self.assertEqual(packaging.output("vercmp", version, "1:0.1.0-1"), "-1")
                self.assertEqual(packaging.output("vercmp", version, "1.0.0-1"), "1")
            if ARTIFACTS and FORMAT != "dir":
                ARTIFACTS.mkdir(parents=True, exist_ok=True)
                for artifact in staged.glob("*.pkg.tar.*"):
                    shutil.copyfile(artifact, ARTIFACTS / artifact.name)
            if FORMAT == "dir":
                listing = "\n".join(packaging.payload_files(staged / "linux-root"))
                for excluded in ["debug.log", "stale.log", "stale.pkg", "previous.pkg", "stale-nested.log"]:
                    self.assertNotIn(excluded, listing)
                self.assertIn("licenses/voice/", listing)
                with self.assertRaisesRegex(ValueError, "already exists"):
                    packaging.native_package(staged, "0.1.0-test", FORMAT)
            with self.assertRaisesRegex(ValueError, "semantic application version"):
                packaging.native_package(staged, "0.1.0\nmalformed", FORMAT)
            (staged / "serein").write_bytes(b"MZ synthetic wrong architecture")
            with self.assertRaisesRegex(ValueError, "ELF executable"):
                packaging.native_package(staged, "0.1.0", FORMAT)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--format", choices=["arch", "dir"], default="dir")
    parser.add_argument("--artifacts", type=Path, help="Retain synthetic packages for repository checks")
    args, remaining = parser.parse_known_args()
    FORMAT = args.format
    ARTIFACTS = args.artifacts
    unittest.main(argv=[__file__, *remaining])
