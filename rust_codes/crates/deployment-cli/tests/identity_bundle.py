"""Cross-read both BFF format-2 implementations and compare deterministic releases."""

import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

ROOT = Path(__file__).resolve().parents[4]
sys.path.insert(0, str(ROOT))
from examples.bff import deployment

CLI = ROOT / "rust_codes/target/debug/ai-gateway"


def invoke(*args, success=True):
    process = subprocess.run(
        [CLI, "identity-bundle", *args], cwd=ROOT, capture_output=True, text=True
    )
    assert (process.returncode == 0) is success, (args[:1], process.stderr)
    return process.stdout.strip()


def test(root):
    rust, original, versions = (root / n for n in ("rust", "python", "versions"))
    expected = deployment.build(original)
    assert json.loads(invoke("build", rust)) == expected
    assert (rust / deployment.BUNDLE).read_bytes() == (
        original / deployment.BUNDLE
    ).read_bytes()
    assert (rust / deployment.MANIFEST).read_bytes() == (
        original / deployment.MANIFEST
    ).read_bytes()
    assert json.loads(invoke("verify", original)) == expected
    bundle = deployment.read_bundle(rust)
    assert bundle.manifest == expected
    with ThreadPoolExecutor(max_workers=4) as pool:
        staged = set(pool.map(lambda _: invoke("stage", original, versions), range(8)))
    assert len(staged) == 1
    target = bundle.stage(versions)
    assert str(target) in staged
    first = target / "examples/bff/proxy.py"
    first.write_text("modified")
    invoke("stage", original, versions, success=False)
    first.unlink()
    first.symlink_to(ROOT / "examples/bff/proxy.py")
    invoke("stage", original, versions, success=False)
    archive = rust / deployment.BUNDLE
    archive.write_bytes(archive.read_bytes() + b"changed")
    invoke("verify", rust, success=False)
    manifest = rust / deployment.MANIFEST
    expected.update(
        bytes=archive.stat().st_size,
        sha256=hashlib.sha256(archive.read_bytes()).hexdigest(),
    )
    expected["files"][0]["name"] = "../elsewhere.py"
    manifest.write_text(json.dumps(expected))
    invoke("verify", rust, success=False)
    print(
        f"{len(bundle.files)} BFF source members, manifest and ZIP bytes match; staging, reuse and integrity checks passed."
    )


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as scratch:
        test(Path(scratch))
