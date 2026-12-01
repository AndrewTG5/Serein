"""Build and inspect unsigned native Arch Linux packages or directory trees from xtask's release files.

No installation or application launch. Uses only Python's standard library and
Arch/desktop tools; run through cargo xtask package.
"""

import argparse
import filecmp
import os
from pathlib import Path
import platform
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile


def output(*args, cwd=None):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


def checked(*args, cwd=None):
    subprocess.run(args, cwd=cwd, check=True)


def copy(source, destination, manifest=None):
    manifest = source if manifest is None else manifest
    if source.is_symlink() or manifest.is_symlink():
        raise ValueError(f"Refusing symlink in package input: {source}")
    if source.is_dir():
        destination.mkdir(parents=True, exist_ok=True)
        for child in sorted(manifest.iterdir()):
            copy(source / child.name, destination / child.name, child)
    else:
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, destination)


def payload_files(root):
    return sorted(p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file())


def stage_payload(root, stage, prefix="usr"):
    """Copy the shared, allowlisted native installation payload."""
    if prefix != "usr":
        raise ValueError("Installation prefix must be usr")
    doc = stage / prefix / "share/doc/serein"
    copy(root / "serein", stage / prefix / "bin/serein")
    desktop = stage / prefix / "share/applications/cz.viceverse.serein.desktop"
    desktop.parent.mkdir(parents=True)
    desktop.write_text(Path("packaging/linux/serein.desktop").read_text(), encoding="utf-8")
    copy(Path("packaging/linux/hicolor"), stage / prefix / "share/icons/hicolor")
    for name in ["README.md", "LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md"]:
        copy(root / name, doc / name)
    for name in ["NotoSansCJK-LICENSE.txt", "NotoSansArabic-OFL.txt", "NotoSansMath-OFL.txt", "NotoSansSymbols2-OFL.txt", "Inter-OFL.txt",
                 "Bangers-OFL.txt", "BioRhyme-OFL.txt", "CherryBombOne-OFL.txt", "Chicle-OFL.txt",
                 "Compagnon-OFL.txt", "MuseoModerno-OFL.txt", "PixelifySans-OFL.txt", "Ribes-OFL.txt",
                 "Sinistre-OFL.txt", "ZillaSlab-OFL.txt", "PlaypenSans-OFL.txt", "Orbitron-OFL.txt",
                 "NewRocker-OFL.txt", "Kalam-OFL.txt",
                 "Twemoji-CC-BY-4.0.txt", "Unicode-LICENSE.txt", "Phosphor-Icons-MIT.txt",
                 "Simple-Icons-CC0.txt"]:
        copy(root / "licenses" / name, doc / "licenses" / name)
    for name in ["files", "notifications", "login", "audio", "voice", "dependencies"]:
        copy(root / "licenses" / name, doc / "licenses" / name, Path("assets/licenses") / name)
    for path in [stage, *stage.rglob("*")]:
        path.chmod(0o755 if path.is_dir() or path == stage / prefix / "bin/serein" else 0o644)


def native_elf(root):
    machine = {"x86_64": 62}.get(platform.machine())
    with (root / "serein").open("rb") as stream:
        header = stream.read(20)
    if (sys.platform != "linux" or machine is None or len(header) != 20
            or header[:6] != b"\x7fELF\x02\x01"
            or struct.unpack("<H", header[18:20])[0] != machine):
        raise ValueError("Expected a native little-endian x86_64 ELF executable")


def check_payload(stage, extracted):
    expected = payload_files(stage)
    if payload_files(extracted) != expected:
        raise ValueError("Package payload differs from staged allowlist")
    for name in expected:
        path = extracted / name
        if path.is_symlink() or not filecmp.cmp(stage / name, path, shallow=False):
            raise ValueError(f"Package changed file contents: {name}")


def native_package(root, application_version, format):
    native_elf(root)
    # Versions enter native metadata and shell build recipes: accept semver only.
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?", application_version):
        raise ValueError("Expected a semantic application version")
    if format == "dir":
        destination = root / "linux-root"
        # Never recursively delete a previous tree supplied by another invocation.
        if destination.exists() or destination.is_symlink():
            raise ValueError(f"Staging destination already exists; move it aside first: {destination}")
        stage_payload(root, destination)
        print(f"Linux installation tree: {destination}")
        return
    os_release = platform.freedesktop_os_release()
    distro = os_release["ID"]
    if distro != "arch" and "arch" not in os_release.get("ID_LIKE", "").split():
        raise ValueError(f"Build {format} natively on Arch Linux, not {distro}")
    if os.getuid() == 0:
        raise ValueError("Run Arch builds as an unprivileged user; makepkg refuses root")
    with tempfile.TemporaryDirectory(prefix="serein-linux-package-") as directory:
        temporary = Path(directory).resolve()
        stage = temporary / "payload"
        stage_payload(root, stage)
        checked("desktop-file-validate", str(stage / "usr/share/applications/cz.viceverse.serein.desktop"))
        libraries = output("ldd", str(stage / "usr/bin/serein"))
        if "not found" in libraries:
            raise ValueError(f"Unresolved packaged executable dependencies:\n{libraries}")
        artifact = arch_package(temporary, stage, application_version, libraries)
        destination = root / artifact.name
        shutil.copyfile(artifact, destination)
        print(f"Unsigned native {distro} package: {destination} ({destination.stat().st_size} bytes)")


def direct_library_paths(binary, libraries):
    resolved = {}
    for line in libraries.splitlines():
        match = re.match(r"^\s*(\S+)\s+=>\s+(/\S+)", line)
        if match:
            resolved[match.group(1)] = match.group(2)
            resolved[Path(match.group(1)).name] = match.group(2)
            continue
        match = re.match(r"^\s*(/\S+)", line)
        if match:
            resolved[Path(match.group(1)).name] = match.group(1)
    needed = re.findall(
        r"\(NEEDED\)\s+Shared library:\s+\[([^\]]+)\]",
        output("readelf", "-d", str(binary)),
    )
    paths = []
    for soname in needed:
        path = resolved.get(soname)
        if path is None:
            raise ValueError(f"Unresolved direct shared library: {soname}")
        paths.append(path)
    return paths


def arch_package(temporary, stage, application_version, libraries):
    # pacman's letter suffix sorts below the final version; '_' sorts above it.
    version = application_version.replace("-", "pre.", 1).replace("-", ".")
    depends = {"vulkan-icd-loader", "libxkbcommon",
               "wayland", "dbus", "xdg-desktop-portal",
               "gst-plugins-good", "gst-plugins-base", "gst-plugins-bad-libs",
               "gst-plugin-pipewire"}
    # Only direct DT_NEEDED libraries; pacman resolves transitive shared libraries itself.
    # The owning package is required; its installed build revision is not an ABI floor.
    for path in direct_library_paths(stage / "usr/bin/serein", libraries):
        owner = output("pacman", "-Qqo", path)
        if owner in {"zlib", "zlib-ng-compat"} or Path(path).name.startswith("libz.so"):
            depends.add("libz.so")
            continue
        depends.add(owner)
    if any(not re.fullmatch(r"[A-Za-z0-9@._+:>=-]+", item) for item in depends):
        raise ValueError("Invalid native Arch dependency metadata")
    (temporary / "PKGBUILD").write_text(
        f"pkgname=serein\npkgver='{version}'\npkgrel=1\nepoch=1\n"
        "pkgdesc='Unofficial native Discord client'\n"
        f"arch=('{platform.machine()}')\nurl='https://github.com/AndrewTG5/Serein'\n"
        "license=('MIT' 'Apache-2.0')\noptions=('!strip' '!debug' '!lto')\n"
        + "depends=(" + " ".join(f"'{item}'" for item in sorted(depends)) + ")\n"
        "optdepends=('kwallet: OS keyring for saved logins (or any org.freedesktop.secrets provider)' "
        "'gst-plugin-va: hardware screen encoding and video decoding' 'gst-libav: inline video')\n"
        "package() { cp -a \"$startdir/payload/.\" \"$pkgdir/\"; }\n", encoding="utf-8")
    checked("makepkg", "--nodeps", "--noconfirm", cwd=temporary)
    artifact, = temporary.glob("serein-*.pkg.tar.*")
    archive = temporary / "payload.tar"
    with archive.open("wb") as stream:
        subprocess.run(["bsdtar", "-cf", "-", "--format=ustar", "@" + str(artifact)], stdout=stream, check=True)
    extracted = temporary / "extracted"
    extracted.mkdir()
    with tarfile.open(archive) as contents:
        metadata = contents.extractfile(".PKGINFO").read().decode()
        for item in [f"pkgname = serein", f"pkgver = 1:{version}-1", f"arch = {platform.machine()}",
                     *(f"depend = {dependency}" for dependency in depends)]:
            if item not in metadata.splitlines():
                raise ValueError(f"Missing Arch metadata: {item}")
        for member in contents:
            path = Path(member.name)
            if (path.is_absolute() or ".." in path.parts
                    or not (member.isfile() or member.isdir()) or member.uid or member.gid):
                raise ValueError(f"Unsafe Arch archive member: {member.name}")
            if member.name in {".PKGINFO", ".BUILDINFO", ".MTREE"}:
                continue
            expected_mode = 0o755 if member.isdir() or member.name == "usr/bin/serein" else 0o644
            if member.mode != expected_mode:
                raise ValueError(f"Incorrect Arch payload mode: {member.name}")
            contents.extract(member, extracted, filter="data")
    check_payload(stage, extracted)
    print("Arch smoke passed: metadata, dependencies, payload contents, modes, owners and no scripts.")
    return artifact


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("staged_directory", type=Path)
    parser.add_argument("application_version")
    parser.add_argument("--format", choices=["arch", "dir"], default="arch")
    arguments = parser.parse_args()
    root = arguments.staged_directory.resolve()
    native_package(root, arguments.application_version, arguments.format)
