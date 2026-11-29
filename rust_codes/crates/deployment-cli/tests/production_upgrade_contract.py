"""Compare the offline CLI with production's original file operations using disposable inputs."""

import ast
from hashlib import sha256
import importlib.util
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
from tempfile import TemporaryDirectory
import warnings
import zipfile

HERE = Path(__file__).resolve()
ROOT = HERE.parents[4]
PROD = ROOT / "examples/company_ai_access/deployment/production"
CLI = Path(sys.argv[1])
spec = importlib.util.spec_from_file_location("original_upgrade", PROD / "upgrade.py")
original = importlib.util.module_from_spec(spec)
spec.loader.exec_module(original)
WINDOWS = "examples/company_ai_access/windows/"
PROOF = "docs/company-ai-internal-signing/linux-verification.json"
HELPER = """location /unrelated { return 404; }
location = /company-ai/downloads/Get-CompanyAIKey.ps1 {
    allow 192.0.2.1/32;
    deny all;
    proxy_pass http://127.0.0.1:8013;
    proxy_set_header X-Forwarded-For $remote_addr;
}
"""


def archive(
    path,
    entries,
    *,
    signed=False,
    version="1.1.3",
    manifest_edit=None,
    additional=None,
    duplicate=None,
):
    manifest = {
        "version": version,
        "portal": "https://changdar-server.mooo.com",
        "signed": signed,
        "files": [
            {"name": n, "bytes": len(b), "sha256": sha256(b).hexdigest()}
            for n, b in entries.items()
        ],
    }
    if manifest_edit:
        manifest_edit(manifest)
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as zipout:
        for name, body in entries.items():
            zipout.writestr(name, body)
        zipout.writestr("release.json", json.dumps(manifest, ensure_ascii=False))
        if additional:
            zipout.writestr(*additional)
        if duplicate:
            with warnings.catch_warnings():
                warnings.simplefilter("ignore", UserWarning)
                zipout.writestr(duplicate, entries[duplicate])
    return sha256(path.read_bytes()).hexdigest()


def invoke(command, *args, ok=True):
    p = subprocess.run([CLI, "production-upgrade", command, *args], capture_output=True)
    assert (p.returncode == 0) == ok, (command, p.returncode, p.stderr.decode())
    if ok:
        return json.loads(p.stdout)


def files(path):
    return {
        f.relative_to(path).as_posix(): f.read_bytes()
        for f in path.rglob("*")
        if f.is_file()
    }


def smoke_report():
    # An independent oracle covers new named checks published by the canonical smoke.
    tree = ast.parse((PROD / "smoke.py").read_text())
    keys = {
        node.slice.value
        for node in ast.walk(tree)
        if isinstance(node, ast.Subscript)
        and isinstance(node.value, ast.Name)
        and node.value.id == "checks"
        and isinstance(node.ctx, ast.Store)
        and isinstance(node.slice, ast.Constant)
    }
    assert len(keys) == 22
    return {
        "checks": dict.fromkeys(keys, True),
        "environment": "production",
        "mode": "public_bff",
        "model_calls": 1,
        "disposable_device_revoked_and_key_deleted": True,
    }


def exercise(root):
    package = root / "release.zip"
    nginx = root / "nginx.conf"
    nginx.write_text(HELPER)
    entries = {
        "examples/company_ai_access/app.py": b"# fixture",
        "docs/X.txt": "範例".encode(),
    }
    digest = archive(package, entries, additional=("README-release.txt", b"title\n"))

    def source(digest, ver="1.1.3"):
        return ["--archive", package, "--sha256", digest, "--source-version", ver]

    def stage(tag, digest, *, ok=True, input_file=None, version="1.1.3"):
        release = root / "releases" / tag
        conf = root / "configs" / (tag + ".conf")
        result = invoke(
            "stage",
            *source(digest, version),
            "--output",
            release,
            "--nginx-input",
            input_file or nginx,
            "--nginx-output",
            conf,
            ok=ok,
        )
        return release, conf, result

    old_mask = os.umask(0o077)
    try:
        dest, new_nginx, result = stage("fresh", digest)
    finally:
        os.umask(old_mask)
    save = root / "old" / "original"
    original.unpack(package, save, digest)
    assert files(dest) == files(save)
    assert new_nginx.read_text() == original.installer_route(
        original.launcher_route(nginx.read_text())
    )
    assert (
        stat.S_IMODE(dest.stat().st_mode)
        == stat.S_IMODE(dest.parent.stat().st_mode)
        == 0o755
    )
    for absolute in dest.rglob("*"):
        assert stat.S_IMODE(absolute.stat().st_mode) == (
            0o755 if absolute.is_dir() else 0o644
        )
    assert (
        result["version"] == "1.1.3"
        and result["files"] == 2
        and not result["windows_installer_present"]
    )
    assert nginx.read_text() == HELPER
    stage("fresh", digest, ok=False)
    _, another, _ = stage("second", digest, input_file=new_nginx)
    assert new_nginx.read_bytes() == another.read_bytes()

    def rejected(tag, digest, **params):
        d, n, _ = stage(tag, digest, ok=False, **params)
        assert not d.exists() and not n.exists()

    rejected("checksum", "0" * 64)
    rejected("matching-version", digest, version="1.1.4")
    rejected(
        "wrong-portal",
        archive(
            package,
            entries,
            manifest_edit=lambda m: m.update(portal="https://other.invalid"),
        ),
    )
    rejected(
        "entry-checksum",
        archive(
            package,
            entries,
            manifest_edit=lambda m: m["files"][0].update(sha256="0" * 64),
        ),
    )
    rejected(
        "entry-size",
        archive(
            package, entries, manifest_edit=lambda m: m["files"][0].update(bytes=0)
        ),
    )
    rejected("duplicate", archive(package, entries, duplicate="docs/X.txt"))
    rejected(
        "unlisted", archive(package, entries, additional=("extra.txt", b"undeclared"))
    )
    rejected(
        "repeat-manifest",
        archive(
            package, entries, manifest_edit=lambda m: m["files"].append(m["files"][0])
        ),
    )
    rejected("noncanonical", archive(package, {"docs/./X.txt": b"fixture"}))
    alias = zipfile.ZipInfo("alias")
    alias.create_system = 3
    alias.external_attr = (stat.S_IFLNK | 0o777) << 16
    rejected("symlink", archive(package, entries, additional=(alias, b"docs/X.txt")))
    other = root / "unsafe-policy.conf"
    other.write_text(HELPER.replace("http://127.0.0.1:8013", "http://127.0.0.1:1"))
    rejected("wrong-policy", archive(package, entries), input_file=other)
    other.write_text(
        new_nginx.read_text().replace("allow 192.0.2.1/32;", "allow 127.0.0.1;", 1)
    )
    rejected(
        "inconsistent-existing", digest=archive(package, entries), input_file=other
    )

    names = [
        "Setup-CompanyAI.ps1",
        "Get-CompanyAIKey.ps1",
        "Start-CompanyCodex.ps1",
        "Start-CompanyAntigravity.ps1",
        "changdar-ai-setup.exe",
    ]
    signed = entries | {WINDOWS + n: b"synthetic-public" + n.encode() for n in names}
    proof = {n: {"exit_code": 0} for n in names}
    signed[PROOF] = json.dumps(proof).encode()
    rejected("unsigned", archive(package, signed))
    rejected(
        "missing-exe",
        archive(
            package,
            {k: v for k, v in signed.items() if not k.endswith(".exe")},
            signed=True,
        ),
    )
    rejected(
        "wrong-proof",
        archive(
            package,
            signed | {PROOF: json.dumps(proof | {names[3]: {"exit_code": 1}}).encode()},
            signed=True,
        ),
    )
    digest = archive(package, signed, signed=True, version="1.1.5")
    d, _, result = stage("signed", digest, version="1.1.5")
    assert original.has_antigravity_installer(d, {"signed": True})
    assert (
        result["antigravity_installer_verified"] and result["windows_installer_present"]
    )
    receipt = root / "smoke.json"

    def verify(report, ok):
        receipt.write_text(json.dumps(report))
        return invoke(
            "verify-smoke", *source(digest, "1.1.5"), "--receipt", receipt, ok=ok
        )

    report = smoke_report()
    assert verify(report, True)["checks"] == 22
    for check in report["checks"]:
        verify(
            report
            | {"checks": {k: v for k, v in report["checks"].items() if k != check}},
            False,
        )
    for k, v in (
        ("environment", "dev"),
        ("mode", "direct"),
        ("model_calls", 0),
        ("disposable_device_revoked_and_key_deleted", False),
    ):
        verify(report | {k: v}, False)
    verify(report | {"checks": report["checks"] | {"unexpected": False}}, False)
    print(
        "Production package extraction, modes, nginx policy, 22 public-BFF acceptance checks and failure cleanup passed."
    )


if __name__ == "__main__":
    with TemporaryDirectory(prefix="company-upgrade-fixture-") as temp:
        exercise(Path(temp))
