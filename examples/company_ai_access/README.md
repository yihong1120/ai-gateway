# Company AI Access

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

Follow the root [contributor guide](../../CONTRIBUTING.md) for installation, tests and releases.

Company AI Access provides device approval, time-limited keys and forwarding to LiteLLM for company users of Claude Code, Codex and Google Antigravity for desktop. Users sign in to the existing website to approve a device. Device approval introduces no additional user login or refresh token.

## Directory layout

| Location | Responsibility |
| --- | --- |
| `app.py`, `runtime.py` | FastAPI assembly and the lifecycle of PostgreSQL, HTTP and background maintenance |
| `config.py` | Configuration snapshot validated at start-up |
| `routers/`, `schemas.py` | HTTP interfaces and request and response contracts |
| `services/` | Device approval, key delivery, renewal, revocation and stream forwarding |
| `protocols/` | Request filtering for Anthropic Messages, OpenAI Responses and Chat Completions, and the Codex model catalogue |
| `adapters/` | LiteLLM, the Keycloak directory and the WebUI bridge |
| `storage/` | Asynchronous PostgreSQL repository, encryption keys and schema initialisation |
| `windows/`, `ui/` | Employee setup tools and the approval page |
| `cli/` | Administration, source releases, API contract export and legacy data import |
| `deployment/` | Production deployment, rollback, the Windows EXE and signing tools |

User authentication is implemented in `examples.identity`. Device credentials have their own permissions and lifecycle. On start-up the service retains its settings, repository, LiteLLM client, directory client and HTTP client. Requests use the existing bridge/BFF proof keys and parsed network ranges. Restart the service after changing its configuration.

## Running and administering the service

Create a private `config.local.toml` using `[company_ai_access]` in the root [configuration template](../../config.example.toml). Required settings include the HTTPS origin, local PostgreSQL, state directory, LiteLLM master key, model list and directory configuration. Explicitly allow the company LAN/VPN in `AI_ACCESS_INFERENCE_CIDRS`. Denied network ranges take precedence.

```bash
uv run --frozen --no-dev --extra company-ai-access ai-gateway exec company_ai_access -- python -m uvicorn examples.company_ai_access.app:create_app --factory --host 127.0.0.1 --port 8013 --workers 1
uv run --frozen --no-dev --extra company-ai-access ai-gateway exec company_ai_access -- python -m examples.company_ai_access.cli.ops status
uv run --frozen --no-dev --extra company-ai-access ai-gateway exec company_ai_access -- python -m examples.company_ai_access.cli.ops maintain
uv run --frozen --no-dev --extra company-ai-access ai-gateway exec company_ai_access -- python -m examples.company_ai_access.cli.ops revoke-user SUBJECT
```

Administrative commands acquire the registry lease. Stop the API using that registry before running them. WebUI integrates its existing login through `adapters.webui.install_webui` and forwards requests over a private loopback bridge. The standalone API can use OIDC tokens with a fixed issuer and audience. The BFF supplies additional proof of origin. An origin header alone cannot authenticate a user or device.

## Device approval and key delivery

1. The Windows tool installs the CLI before requesting approval with PKCE.
2. The user signs in to the website, compares the code and explicitly approves the device. The service determines the account and available models.
3. The service encrypts and stores the original key before creating the same key in LiteLLM. This lets it reconcile an interrupted delivery.
4. The tool stores the credential using the current user's DPAPI. A replaced device is revoked only after successful acknowledgement (ACK).
5. Unacknowledged, expired and revoked devices cannot renew. Failed upstream blocks remain pending for retry.

The default lease is 30 days. A device must be approved again within 90 days of its first approval. A directory outage does not extend a lease. Revocation first denies new requests locally, then blocks the key upstream. Streams already sent continue running. The key is a bearer credential. The device name provides no hardware binding.

LiteLLM aggregates website and CLI usage using the immutable user `sub`. Concurrent usage does not reserve funds, so requests already in flight may take total spending beyond the budget limit.

## Antigravity on Windows

On the company LAN or VPN, open the signed changdar-ai installer with Antigravity support. Employees already enrolled for Claude Code or Codex can select just “Antigravity” to reuse a valid device credential. On a new device, select the required tools together, then approve in the browser. For PowerShell setup, use the signed script from the same release.

```powershell
.\Setup-CompanyAI.ps1 -Portal https://changdar-server.mooo.com -Tools Antigravity
```

To update an existing Antigravity command, run the signed setup script from version 1.4.2 or later with `-Tools Antigravity -RepairPathOnly`, then open a new terminal.

Exit Antigravity completely, then open “ChangDar AI - Antigravity” from the Start menu or enter `antigravity` in a new terminal. This launcher supports the Windows desktop application from version 2.15.0. At each launch it reads the models approved for the device, obtains the key from the current Windows user's DPAPI credential and passes it only to that instance of the application. Gateway settings supplied by an administrator through MDM take precedence. [Google enterprise gateway documentation](https://docs.cloud.google.com/gemini/enterprise/docs/ai-developer-tools/deploy-enterprise-gateway)

The application's gateway URL is `/company-ai/v1/antigravity`. It sends ordinary, streaming and tool requests to `/v1/chat/completions` under that URL. The company gateway validates the device, forwards the request to LiteLLM using the same employee virtual key and attributes usage to the linked account's `sub`. The model list comes from `GET /company-ai/v1/antigravity/config`.

## PostgreSQL and backups

`AI_ACCESS_DATABASE_URL` accepts only loopback or a local Unix socket. There is no SQLite fallback. `AI_ACCESS_DB_SCHEMA` defaults to `company_ai_access`. Development has its own schema and encryption key. `AI_ACCESS_STATE_DIR` must be a private directory and holds `access.key` and the local worker lock.

Back up the PostgreSQL schema, its matching `access.key` and private configuration. An existing registry requires its original key. Preserve the current registry during a routine application rollback to avoid reactivating revoked credentials. Only deployments still using a legacy SQLite registry need the following migration. Stop the service first.

```bash
uv run --frozen --no-dev --extra company-ai-access ai-gateway exec company_ai_access -- python -m examples.company_ai_access.cli.migrate          # read-only preview
uv run --frozen --no-dev --extra company-ai-access ai-gateway exec company_ai_access -- python -m examples.company_ai_access.cli.migrate --apply  # import into an empty PostgreSQL target
```

The import preserves the original key, ciphertext and source files. It can retry the same snapshot. Once PostgreSQL accepts new writes, use PostgreSQL as the current database.

## Release and verification

```bash
uv run --frozen --no-dev --extra company-ai-access ai-gateway exec company_ai_access -- python -m examples.company_ai_access.cli.release --help
uv run --frozen --no-dev --extra company-ai-access ai-gateway exec company_ai_access -- python -m examples.company_ai_access.cli.export_contract
```

A single source release generator replaces the earlier separate handover ZIP. Follow the [signing procedure](deployment/windows/README.md) for Windows scripts and the EXE. See the [production deployment guide](deployment/production/README.md) for updates and rollback. Enabling Codex requires an approved CLI version and a catalogue matching the complete model list.

The external contracts are documented in [OpenAPI](../../docs/company-ai-access-openapi.json), the [Flutter integration guide](../../docs/company-ai-access-flutter-handoff.md) and the [Codex design](../../docs/company-ai-codex-design.md). Historical verification records are kept in `docs/`, outside individual source releases. Check the target host for its current state.

### Company resource MCP release candidate (1.3.0)

The new `windows/Setup-CompanyAI.ps1` supports the server's optional public `mcp` policy. It merges the designated company MCP entry into the company Codex home and the Claude configuration, preserves other MCP settings and includes its changes in installation rollback. Backends without the MCP policy continue to use the existing flow. Each CLI uses native company OAuth on first access to a resource. Model device keys and MCP tokens are managed separately.

The backend in `company_mcp/` is disabled by default. The [company CLI design](../../docs/company-ai-codex-design.md) covers configuration, schema upgrades, Keycloak public clients, introspection and release checks. Source candidate 1.3.0 has yet to be signed or deployed. Before replacing the production downloads, re-sign the PS1 files, build and sign the EXE through the established process, then complete Windows and live OAuth/refresh acceptance testing.
