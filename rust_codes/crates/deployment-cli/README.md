# Running the Rust services

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

`ai-gateway native` reads the same `config.local.toml` and uses executables in the CLI directory. Use `native --bin-dir <directory>` for a different build directory. Run the examples from the repository root.

```sh
cargo build --locked --release --workspace --all-features --manifest-path rust_codes/Cargo.toml
rust_codes/target/release/ai-gateway --config /etc/ai-gateway/config.local.toml native run --company-ai-bridge listener gateway
```

In the existing `[webui]` section, set `WEBUI_PORT` for the browser listener and `RUST_WEBUI_HOST_PORT` for the separate stock Open WebUI loopback port, for example 8080 and 28080. That host continues to provide WebUI session lookups. `DATABASE_URL` must point to its PostgreSQL database. Keep the existing registry, LiteLLM, network, Keycloak and key settings under `[company_ai_access]`. Set `AI_ACCESS_BRIDGE_KEY` to at least 32 printable ASCII characters. The launcher supplies the shared key to the listener and gateway. If both configuration sections specify it, the values must match. The existing reverse proxy provides the public ingress. [Gateway service and tests](../model-gateway/README.md)

If the reverse proxy on the same host appends the client IP it observed to the right of `X-Forwarded-For` on every request, specify its loopback address.

```sh
rust_codes/target/release/ai-gateway --config /etc/ai-gateway/config.local.toml native run --company-ai-bridge --ai-proxy-peer 127.0.0.1 listener gateway
```

When the group includes `gateway`, the listener connects to its `RUST_MODEL_GATEWAY_LISTEN`, which defaults to `127.0.0.1:18013`. When running the listener alone, use `[webui].AI_ACCESS_BRIDGE_URL` for a separate gateway. The existing `[webui].AI_ACCESS_ENABLED=true` also enables bridging. Without a configured proxy, the listener uses the actual TCP peer. Restrict sockets that accept forwarding headers to the designated trusted proxy.

## Services and databases

| CLI service name | TOML section | Default port |
| --- | --- | --- |
| listener, host (external Open WebUI) | webui | 8080, 28080 |
| gateway | company_ai_access | 18013 |
| identity, chat | webui | 18083, 18082 |
| agent, worker, eip | webui | 18091, 18094 (live worker counters), 18093 |
| management, usage | identity, ai_usage | 18005, 18012 |
| mcp, mcp-authority | company_mcp, webui | 18090, 18092 |

When several services are selected, the launcher connects the listener, BFF and service addresses. For example, `native run listener identity chat agent` connects Visionnaire chat to its private socket, on port 28082 by default. Override it at installation with `COMPANY_AGENT_VISIONNAIRE_PORT`. A single service replaces the CLI process, allowing separate systemd services with their own Unix accounts. Groups use the launching account. If one child exits, the whole group stops. On SIGTERM or SIGINT it allows up to 20 seconds for cleanup before reaping the children.

Agent and document services use WebUI's job database, private directories and existing keys. Set `COMPANY_AGENT_DATABASE_URL` and `EIP_DATABASE_URL` for separate databases. `workflow-schema` checks and applies the schema. `setup --apply` upgrades it and creates keys for a fresh, empty dataset. Subsequent runs retain existing keys. Encrypted installations require their original keys.

```sh
rust_codes/target/release/ai-gateway --config /etc/ai-gateway/config.local.toml native setup agent eip
rust_codes/target/release/ai-gateway --config /etc/ai-gateway/config.local.toml native setup --apply agent eip
```

By default the worker also dispatches compatible v31 jobs. Run from the repository and point `COMPANY_AGENT_GRAPH_PYTHON` at Python with the host packages installed. `native run --native-only-worker worker` claims only natively executable jobs. For host callbacks, set the same `RUST_AGENT_PIPE_SOCKET` on chat and the original WebUI host. The document host and eip share `RUST_EIP_HOST_SOCKET`. Set `RUST_AGENT_WEBUI_EVENT_SOCKET` for worker notifications or reuse the EIP socket. Put each socket in a private directory owned by the service account. The existing deployment provides the host, LiteLLM, Keycloak and PostgreSQL. [Agent execution modes](../company-agent/README.md)

### Starting chat and the document workbench together

Run the following from the repository root. Merge these settings into the existing `[webui]` section, retaining the data directory, database, WebUI session signing key and model settings. Substitute actual installation paths. The service account must own the sockets' parent directory, mode 0700.

```toml
[webui]
RUST_WEBUI_PYTHON = "/opt/webui/bin/python"
RUST_WEBUI_HOST_PORT = 28080
RUST_EIP_HOST_SOCKET = "/run/ai-gateway/eip.sock"
RUST_AGENT_PIPE_SOCKET = "/run/ai-gateway/agent-pipe.sock"
RUST_WEBUI_USAGE_FUNCTIONS = "1"
```

```sh
rust_codes/target/release/ai-gateway --config /etc/ai-gateway/config.local.toml native run host listener chat worker eip
```

`host` uses the original Open WebUI Python executable to serve one loopback host. It loads the Rust document, calendar and chat interfaces and uses the existing session signing key and data directory. When `worker` is selected, the separate worker alone holds the dispatch lock. The hybrid worker in the same group defaults to `RUST_WEBUI_PYTHON`. Set `COMPANY_AGENT_GRAPH_PYTHON` for another environment capable of running v31 jobs. For a different installation location, set `RUST_WEBUI_ADAPTER_DIR` to the directory containing `serve_host.py`. An independently deployed host can set the same sockets and factory in its existing WebUI launcher.

### Rust-only services and standalone WebUI

Run PostgreSQL, Redis, Keycloak, LiteLLM and standalone Open WebUI through the existing deployment. Stock WebUI listens internally, for example at `127.0.0.1:28080`. Set `RUST_WEBUI_HOST_PORT = 28080` in the CLI's `[webui]` section. Configure the Rust chat model connection and WebUI model grants before using ordinary chat. [WebUI connection and headers](../visionnaire-chat/README.md#rust-model-connection-for-stock-open-webui)

```sh
cargo build --locked --workspace --no-default-features --release --manifest-path rust_codes/Cargo.toml
rust_codes/target/release/ai-gateway --config /etc/ai-gateway/config.local.toml \
  native run --rust-only --company-ai-bridge listener gateway identity chat agent worker eip management usage mcp mcp-authority
```

This command starts 11 Rust processes. The CLI removes the repository's Python host and legacy job-executor socket settings from child environments. The worker claims jobs with native implementations. The MCP service accepts paid analysis when the corresponding executor holds the dedicated readiness lock.

To process document uploads and follow-up reminder selections from stock WebUI, configure `RUST_EIP_DOCUMENT_VALVES_FILE` (document settings) and `OFFICIAL_DOCUMENT_LITELLM_API_KEY` in `[webui]`, and grant the user access to the document model in WebUI. [Document workbench configuration](../eip-workbench/README.md)

## Local regression tests

The tests create disposable PostgreSQL, start the Rust gateway and listener, and check reverse-proxied and direct connections, sessions, OIDC subjects, SSE, schemas, keys and group shutdown. PostgreSQL's `pg_config` and `initdb` are required.

```sh
cargo test --locked --manifest-path rust_codes/Cargo.toml -p deployment-cli
cargo build --locked --manifest-path rust_codes/Cargo.toml -p deployment-cli -p workflow-schema -p openwebui-listener -p model-gateway
PYTHONDONTWRITEBYTECODE=1 uv run --frozen --isolated --no-dev --python 3.11 --extra identity-services python rust_codes/crates/openwebui-listener/tests/company_ai_bridge.py rust_codes/target/debug/openwebui-listener rust_codes/target/debug/ai-gateway
```

Enable the Rust daily allowance Pipe and Keycloak billing Filter by setting `RUST_WEBUI_USAGE_FUNCTIONS=1` and a shared `RUST_AGENT_PIPE_SOCKET` on both the original WebUI host and `chat`. The launcher supplies the read-only usage key dedicated to that WebUI. [Identity and allowance settings](../visionnaire-chat/README.md#daily-usage-pipe-and-budget-filter)


### Starting all services together

With the TOML service sections and external PostgreSQL, Redis, LiteLLM and Keycloak configured, the same CLI can start 11 Rust service processes and the Open WebUI host. `[webui].WEBUI_URL` sets the public browser origin. Identity management and WebUI may use different databases.

```sh
rust_codes/target/release/ai-gateway --config /etc/ai-gateway/config.local.toml native run --company-ai-bridge host listener gateway identity chat agent worker eip management usage mcp mcp-authority
```

The standard hybrid worker loads the WebUI ORM with a temporary per-process key. It uses the original host's `WEBUI_SECRET_KEY` or working directory's `.webui_secret_key` only when Function valve encryption or external MCP servers are configured. External MCP servers use the account's existing OAuth settings. MCP analysis jobs receive the public client, issuer and network policy. The private authority holds the introspection and back-end keys.

The stack regression signs in through the real browser entry point, checks the workbench session and verifies that anonymous requests cannot read personal data. It checks the real model gateway, job dispatch, OIDC, administration, usage and public/private MCP endpoints with disposable databases and an isolated network. [Stack start-up test](../../tests/composed_host.py)

## Isolated DEV site

The DEV entry points read `~/.config/ai-gateway-dev/{webui,ai-access,litellm}.json` and `company.json` created by the existing setup in the service account's home directory. Run the release workspace build above from the repository root, then check each service. The WebUI check loads three Rust extensions with the site's Python interpreter.

`native dev webui` uses the hybrid host and an `--all-features` build. The DEV site checks `dev_roles` before the OIDC callback creates an account and session, and loads the existing document, assistant and usage Functions. Use the `native run --rust-only` setup above for standalone Rust service tests.

```sh
rust_codes/target/release/ai-gateway native dev webui --check
rust_codes/target/release/ai-gateway native dev ai-access --check
rust_codes/target/release/ai-gateway native dev litellm --check
```

To run on a host prepared with the original DEV setup, omit `--check`. Each command runs in the foreground and needs the ports assigned to the original DEV units. The public WebUI loopback ingress listens on 18082. The native listener forwards to the DEV host on 28084. AI access on 18083 connects to DEV LiteLLM on 14002. `native dev relay` starts the original topology's Tailscale TCP relay with its single permitted source IP.

The launcher verifies the dedicated DEV PostgreSQL account, port, database, schema, origin, data directory and OIDC settings. After the WebUI OAuth manager validates the provider, Rust parses `dev_roles` and assigns the local `dev-user` or `dev-admin` role. DEV returns 403 on shared Keycloak account management paths and sets `X-AI-Environment: dev` on HTTP responses. The host retains the existing DEV encryption key checks and account connection notices. The deployment uses the original DEV setup to configure Keycloak, create schemas, install third-party WebUI/LiteLLM and generate private snapshots.

The isolated test starts temporary PostgreSQL, DEV WebUI, the listener and model gateway, and exercises the installed OAuth callback using synthetic IdP data. [DEV start-up test](tests/dev_site.py)

## Source release packages

Existing installers identify releases by ZIP, manifest and SHA-256. Rust produces Company AI and identity/BFF packages in the same format. The BFF command can verify older Python-generated versions, unpack into a temporary directory and publish by hash to a designated version directory. Reinstalling the same version checks every file. The packages use the source list for the existing Python installers. Cargo release builds produce the Rust executables.

```sh
rust_codes/target/release/ai-gateway identity-bundle build /tmp/identity-build
rust_codes/target/release/ai-gateway identity-bundle verify /tmp/identity-build
rust_codes/target/release/ai-gateway identity-bundle stage /tmp/identity-build /tmp/identity-versions
rust_codes/target/release/ai-gateway company-ai-release --version 1.1.3 --portal https://ai-dev.changdar-server.mooo.com --output /tmp/company-ai-1.1.3.zip
```

The identity bundle test compares all 170 local source members, the full ZIP and manifest byte for byte, then verifies the same version directory with both implementations. Company AI release tests cover the three existing portals, ZIP bytes, file lists and repeated publication. [Cross-version release regression](tests/identity_bundle.py)

## Offline checks for production upgrades

`ai-gateway production-upgrade stage` takes the release's separately supplied SHA-256, archive and existing nginx configuration. It extracts the archive into a new directory and produces a separate nginx candidate. It verifies the source version, production portal, manifest, every file and the signature-verification receipt, then retains the original download access restrictions. `verify-smoke` rechecks an existing production validation JSON file. Tests remove original acceptance items one by one from a synthetic package to check 22 required checks and a revoked test key. [Upgrade package and receipt tests](tests/production_upgrade_contract.py)

```sh
rust_codes/target/release/ai-gateway production-upgrade stage --help
rust_codes/target/release/ai-gateway production-upgrade verify-smoke --help
```

Antigravity releases must include Linux signature-verification records for each Windows PowerShell script and the installer. nginx copies the existing `Get-CompanyAIKey.ps1` rule. Both output paths must be new.

```sh
rust_codes/target/release/ai-gateway production-upgrade stage \
  --archive source-release.zip --sha256 "$SOURCE_SHA256" --source-version "$SOURCE_VERSION" \
  --output staging/release --nginx-input current-company-ai-production.conf \
  --nginx-output staging/company-ai-production.candidate.conf
```

An operator can take the production smoke-test receipt to an offline working directory to verify the public BFF flow, one model call, test-device revocation and key removal, and the required Windows downloads for that version. The operator supplies the receipt. This command checks its contents. Repeat the check with the same archive and SHA-256. [Installer and receipt tests](tests/production_upgrade_contract.py)

```sh
rust_codes/target/release/ai-gateway production-upgrade verify-smoke \
  --archive source-release.zip --sha256 "$SOURCE_SHA256" --source-version "$SOURCE_VERSION" \
  --receipt production-validation.json
```

### Switching and restoring an existing production site

Only root on the existing `changdar02-System-Product-Name` host may run `production-upgrade apply`. It requires a running Company AI service, private configuration, PostgreSQL registry and original encryption key, and takes the site's upgrade lock. The following command describes the archive, independent SHA-256, approved Codex version and smoke-test program arguments.

```sh
rust_codes/target/release/ai-gateway production-upgrade apply --help
```

The upgrader validates the candidate application as the existing service account. After stopping the service it backs up the registry directory, key and a custom-format pg_dump of the PostgreSQL schema, then switches the configuration, systemd and nginx. Once the service is healthy, the existing Python smoke test makes one billed model call through the public BFF, verifies revocation of the disposable device, and checks the key and version-specific downloads. A private directory under `/var/backups/company-ai-access/<UTC timestamp>` holds the records. On failure, rollback restores the three deployment files and the original service and preserves the most recent device revocations in the database. The tests use temporary directories and a substitute command runner. [Successful upgrades and rollback tests](src/production_upgrade/live/tests.rs)

### Verify a promoted database before startup

For deployments using file synchronisation and PostgreSQL promotion receipts, set systemd’s `ExecStartPre` to `ai-gateway --config <private-config> native verify-promotion --receipts <cutover-directory> --database <database> --owner <role>`. The command checks the file-transfer digest, the unique recorded promotion and the connected database’s name, owner, OID and write mode. It reads the receipts and PostgreSQL catalogue.
