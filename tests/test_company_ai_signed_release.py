"""Signed release upload boundaries and reviewed executable source preservation."""
from __future__ import annotations

import hashlib
import importlib.util
import struct
import zipfile
from pathlib import Path

import pytest

spec = importlib.util.spec_from_file_location(
    'signed_release', Path(__file__).resolve().parents[1] /
    'examples/company_ai_access/deployment/production/signed_release.py',
)
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)

SIGNATURE = '\r\n# SIG # Begin signature block\r\n# ABC\r\n# SIG # End signature block\r\n'


@pytest.mark.parametrize('encoding', ['utf-8', 'utf-8-sig', 'utf-16'])
def test_native_signature_encoding_and_added_separator_preserve_source(encoding):
    original = b"Write-Output 'reviewed'\n"
    signed = (original.decode().replace('\n', '\r\n') + SIGNATURE).encode(encoding)
    release.assert_source_unchanged(original, signed)


@pytest.mark.parametrize('change', ['source', 'after-signature', 'duplicate-signature'])
def test_rejects_executable_changes_or_ambiguous_signature(change):
    original = b"Write-Output 'reviewed'\n"
    text = original.decode() + SIGNATURE
    if change == 'source':
        text = text.replace('reviewed', 'unreviewed')
    elif change == 'after-signature':
        text += 'Write-Output unreviewed'
    else:
        text += SIGNATURE
    with pytest.raises(ValueError):
        release.assert_source_unchanged(original, text.encode())


@pytest.mark.parametrize('name', ['../escape.ps1', '/absolute.ps1', 'nested\\escape.ps1'])
def test_archive_rejects_unsafe_paths_before_extracting(tmp_path, name):
    archive = tmp_path / 'upload.zip'
    with zipfile.ZipFile(archive, 'w') as z:
        z.writestr(name, b'unsafe')
    with pytest.raises(ValueError):
        release.read_zip(archive, hashlib.sha256(archive.read_bytes()).hexdigest())


def test_upload_requires_independent_hash_and_exact_public_file_set(tmp_path):
    archive = tmp_path / 'upload.zip'
    with zipfile.ZipFile(archive, 'w') as z:
        z.writestr('private-key.pem', b'unexpected')
    with pytest.raises(ValueError):
        release.read_zip(archive, '0' * 64)
    with pytest.raises(ValueError):
        release.read_zip(archive, hashlib.sha256(archive.read_bytes()).hexdigest(), public=True)


@pytest.mark.parametrize('reviewed', [release.LEGACY_SCRIPTS, release.SCRIPTS])
def test_signatures_must_cover_exactly_the_scripts_in_that_reviewed_release(tmp_path, reviewed):
    source = {'examples/company_ai_access/windows/' + name: b'reviewed' for name in reviewed}
    required = release.reviewed_scripts(source)
    assert required == reviewed
    archive = tmp_path / 'upload.zip'
    for uploaded in (release.LEGACY_SCRIPTS, release.SCRIPTS):
        with zipfile.ZipFile(archive, 'w') as z:
            for name in uploaded | {'release.json', 'RootCA.cer', 'Publisher.cer'}:
                z.writestr(name, b'fixture')
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        if uploaded == reviewed:
            assert uploaded <= release.read_zip(archive, digest, public=True, scripts=required).keys()
        else:
            with pytest.raises(ValueError, match='unexpected archive entries'):
                release.read_zip(archive, digest, public=True, scripts=required)


def test_exe_build_rejects_archive_manifest_omitting_antigravity(tmp_path, monkeypatch):
    import json
    import sys

    directory = Path(__file__).resolve().parents[1] / 'examples/company_ai_access/deployment/windows/changdar-ai'
    specification = importlib.util.spec_from_file_location('installer_build', directory / 'build.py')
    installer = importlib.util.module_from_spec(specification)
    specification.loader.exec_module(installer)
    archive = tmp_path / 'signed-scripts.zip'
    with zipfile.ZipFile(archive, 'w') as z:
        for name in release.SCRIPTS | {'RootCA.cer', 'Publisher.cer'}:
            z.writestr(name, b'fixture')
        manifest = [{'name': n, 'sha256': hashlib.sha256(b'fixture').hexdigest()} for n in release.LEGACY_SCRIPTS]
        z.writestr('release.json', json.dumps({'files': manifest}))
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    monkeypatch.setattr(
        sys, 'argv', [
            'build.py', '--signed-scripts', str(archive), '--sha256', digest,
            '--output', str(tmp_path / 'out'),
        ],
    )
    with pytest.raises(ValueError, match='must cover every embedded launcher'):
        installer.main()


def test_exe_signing_allows_only_authenticode_header_changes_and_appended_certificate():
    original = bytearray(512)
    original[:2] = b'MZ'
    struct.pack_into('<I', original, 0x3c, 128)
    original[128:132] = b'PE\0\0'
    struct.pack_into('<H', original, 152, 0x10b)
    original[400:408] = b'reviewed'
    signed = bytearray(original)+bytearray(32)
    struct.pack_into('<I', signed, 216, 12345)
    struct.pack_into('<II', signed, 280, len(original), 32)
    release.assert_executable_unchanged(bytes(original), bytes(signed))
    signed[400] = ord('X')
    with pytest.raises(ValueError):
        release.assert_executable_unchanged(bytes(original), bytes(signed))
