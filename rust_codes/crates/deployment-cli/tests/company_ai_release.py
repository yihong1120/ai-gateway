"""Compare bytes, manifest and publication behavior through the Rust release CLI."""

import hashlib
import json
import subprocess
import sys
import tempfile
from pathlib import Path
from zipfile import ZipFile

ROOT = Path(__file__).resolve().parents[4]
sys.path.insert(0, str(ROOT))
from examples.company_ai_access.cli import release

BINARY = Path(sys.argv[1]).resolve()
PACKAGE = Path("examples/company_ai_access")
SETUP = PACKAGE / "windows/Setup-CompanyAI.ps1"
TEMPLATE = b"[string]$Portal = 'https://ai-dev.changdar-server.mooo.com'"
VERSION = "1.2.3-preview.1"
PRIVATE_MARKER = b"synthetic-private-test-value"


def command(source, output, portal, version=VERSION):
    return [
        BINARY,
        "company-ai-release",
        "--version",
        version,
        "--portal",
        portal,
        "--source-root",
        source,
        "--output",
        output,
    ]


def matches(source, directory, portal):
    staged = directory / "rust.zip"
    reference = directory / "python.zip"
    manifest = release.build(source, reference, VERSION, portal)
    result = subprocess.run(
        command(source, staged, portal), check=True, capture_output=True
    )
    with ZipFile(staged) as rust, ZipFile(reference) as original:
        assert rust.namelist() == original.namelist()
        for name in original.namelist():
            assert rust.read(name) == original.read(name), name
            assert PRIVATE_MARKER not in rust.read(name)
    data = reference.read_bytes()
    assert staged.read_bytes() == data, "complete ZIP differs from Python"
    assert json.loads(result.stdout) == {
        "output": str(staged),
        "source_files": len(manifest["files"]),
        "sha256": hashlib.sha256(data).hexdigest(),
    }
    assert subprocess.run(
        command(source, staged, portal), check=False, capture_output=True
    ).returncode
    assert staged.read_bytes() == data
    staged.unlink()
    reference.unlink()


def synthetic(source):
    def write(name, data):
        path = source / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)

    for name in release.EXTRA_FILES:
        write(name, f"public synthetic test file {name}\n".encode())
    write("README-zh-tw.md", "繁體中文測試".encode())
    for name in (
        "README.md",
        "README-zh-tw.md",
        "codex-models.example.json",
        "z.py",
        "z/module.py",
        "nested/中文.py",
        "empty.py",
        "ui/app.js",
        "ui/index.html",
        "windows/tool.ps1",
    ):
        write(PACKAGE / name, b"" if name == "empty.py" else bytes(range(256)) * 100)
    write(SETUP, b"\xef\xbb\xbf" + TEMPLATE + b"\r\n")
    for name in (
        "config.local.toml",
        ".env",
        PACKAGE / "runtime.db",
        PACKAGE / "deployment/excluded.py",
        PACKAGE / "windows/runtime.json",
    ):
        write(name, PRIVATE_MARKER)


def refused(source, output, portal, version=VERSION):
    result = subprocess.run(
        command(source, output, portal, version), check=False, capture_output=True
    )
    assert result.returncode and not output.exists()


def main():
    with tempfile.TemporaryDirectory() as temporary:
        directory = Path(temporary)
        matches(ROOT, directory, release.PORTALS[2])
        source = directory / "source"
        synthetic(source)
        for portal in release.PORTALS:
            matches(source, directory, portal)
        (source / "README-zh-tw.md").unlink()
        (source / PACKAGE / "README-zh-tw.md").unlink()
        matches(source, directory, release.PORTALS[0])
        output = directory / "new.zip"
        portal = release.PORTALS[0]
        refused(source, output, portal + "/")
        for invalid in ("1.2", "1.2.3\n", "1.2.3+git", "1.2.3-"):
            refused(source, output, portal, invalid)
        # An existing archive is never replaced, even with concurrent publication.
        commands = [
            subprocess.Popen(
                command(source, output, portal),
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            for _ in range(2)
        ]
        for process in commands:
            process.communicate(timeout=30)
        assert sorted(p.returncode == 0 for p in commands) == [False, True]
        output.unlink()
        (source / SETUP).write_bytes(TEMPLATE + TEMPLATE)
        refused(source, output, portal)
        (source / SETUP).write_bytes(b"missing")
        refused(source, output, portal)
        (source / SETUP).write_bytes(TEMPLATE)
        linked = source / PACKAGE / "linked.py"
        linked.symlink_to(source / ".env")
        refused(source, output, portal)
        linked.unlink()
        windows = source / PACKAGE / "windows"
        saved = directory / "original-windows"
        windows.rename(saved)
        windows.symlink_to(saved, target_is_directory=True)
        refused(source, output, portal)
        windows.unlink()
        saved.rename(windows)
        shared = source / "examples/shared"
        shared.rename(directory / "outside")
        shared.symlink_to(directory / "outside", target_is_directory=True)
        refused(source, output, portal)
    print(
        "Company AI release ZIP bytes, public source scope, and exclusive publication match."
    )


if __name__ == "__main__":
    main()
