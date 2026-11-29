# Company AI deployment and rollback

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

This directory manages deployment of the standalone Company AI Access API. See the [LiteLLM configuration](../../../litellm/README.md) and the [Windows executable and script signing guide](../windows/README.md).

## Tools

| Tool | Purpose |
| --- | --- |
| `upgrade.py` | Upgrade an existing service, back it up and roll back a failed deployment |
| `run.py` | Build the runtime environment from private service settings |
| `smoke.py` | Check HTTP, identity and the device lifecycle after deployment |
| `internal_ca.py`, `install_internal_ca.py` | Create and install the internal code signing CA |
| `smoke_internal_ca.py` | Verify CA and CRL publication |
| `signed_release.py`, `publish_installer_input.py` | Verify signed scripts and publish inputs for signing the EXE |

These tools maintain existing deployments. The first-install scripts tied to historical hosts, Nginx snapshots and duplicate model policies have been removed. For a first installation, create private settings from `[company_ai_access]` in the root `config.example.toml`, create the service and configure the reverse proxy yourself. For an existing installation, see `upgrade.py --help` for the required arguments. The launcher expects the current source package layout. Older releases retain their own launcher and rollback receipts.

## Source packages

```bash
python -m examples.company_ai_access.cli.release --help
python -m examples.bff.deployment /path/to/staged-release
```

The Company AI release contains the current source, tests and integration contracts. Historical verification reports are stored separately. The BFF generator creates `identity-services.zip` and `bff-artifact.json` with the full dependencies and SHA-256 digests for each file. Verify the two together at deployment. There is no separate copy of `bff-proxy.py` to maintain. New releases are stored in directories named by their hash. The service switches releases using a backed-up systemd drop-in.

## Data and rollback

The service uses local PostgreSQL. Back up its schema, the matching `access.key` and the private settings. `upgrade.py` records a custom-format `pg_dump` of the schema and backs up settings and keys. A routine rollback restores the application, configuration and service entry point. Preserve the current registry so that revoked devices stay revoked. For a legacy SQLite import, see [PostgreSQL and backups](../../README.md#postgresql-and-backups).

Check the health of the API, BFF, Nginx and CA/CRL. Revoke the test keys created by the device smoke test.

`smoke.py --config /private/config.local.toml` reads `KC_BOOTSTRAP_ADMIN_USERNAME` and `KC_BOOTSTRAP_ADMIN_PASSWORD` from the dedicated `[company_ai_smoke]` section. Test model keys are cleaned up using the `[litellm]` settings loaded at the same time. These operator credentials must be separate from the read-only directory account and from runtime service settings. The tool no longer reads `production-keycloak.env`. Do not pass the smoke-test section to WebUI, the Company AI API or ordinary SDK processes. Consult the target host for its actual release path and verification receipts. Historical evidence is in `docs/company-ai-*-production-validation-*.json` at the repository root.
