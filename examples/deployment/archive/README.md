# Local historical archive

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

Version control holds this guide and `integrity.json`. The local `dev/` and `releases/` directories contain historical snapshots, original release packages, signatures and checksums. Their entries in `.gitignore` preserve existing local files.

Current deployments and routine tests run independently of this archive. To restore it, retrieve the original bytes from the release attachments or an existing offline backup. Use the paths in `integrity.json`, stripping the `examples/deployment/archive/` prefix.

```text
/private/ai-gateway-archive/
  dev/<snapshot-name>/...
  releases/<original-release-file>
```

The repository has no central download source and does not automatically fetch files from historical host paths. Preserve the original archives and signatures byte for byte and check them against the version-controlled SHA-256 manifest. This includes archived `.env.example` files. Keep them as historical evidence without converting them to TOML or reusing them as current templates. The public template is `config.example.toml` in the repository root. Operators maintain private settings in `config.local.toml`.

```bash
python -m examples.deployment.tools.verify_archive --archive-dir /private/ai-gateway-archive
```

The strict check fails if any listed file is missing. In a normal checkout, use `python -m examples.deployment.tools.verify_archive --manifest-only` to check the manifest. The standard full validation also checks the manifest and explicitly reports archive content verification as skipped.
