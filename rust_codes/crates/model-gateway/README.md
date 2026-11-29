# Company AI Access

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

The service forwards the existing Company AI Chat Completions, Responses and Anthropic Messages contracts to the configured loopback LiteLLM service. Both Chat Completions aliases are supported. The Rust proxy preserves SSE framing and authenticates each request using the enrolled device key, registry lease, directory membership and model grants. LiteLLM receives the employee's virtual key and registry subject for budget enforcement.

The browser and native routes support device enrolment, PKCE delivery and acknowledgement, current-role authorisation, policy, listing and revocation. The worker reconciles leases and pending upstream key blocks. Static setup assets, allowlisted installer downloads, the Flutter portal and the network-access endpoint use the same inference network policy. Set RUST_MODEL_GATEWAY_WINDOWS_DIR to the directory of an existing signed Windows release when running outside the source checkout.

The service initialises the existing version 1 schema and Fernet key in a fresh private directory. On restart it verifies the registry key fingerprint. For an older SQLite-only installation, run model-gateway import-sqlite to preview its counts and snapshot digest. With both services offline, model-gateway import-sqlite --apply verifies the original sealed keys and imports into an empty PostgreSQL registry. The operation compares the imported rows and preserves the SQLite file. The service takes the same exclusive PostgreSQL runtime lease as the Python application. Load the existing company_ai_access environment section and select a listener using RUST_MODEL_GATEWAY_LISTEN. The default is 127.0.0.1:18013.

```sh
cargo build --release --manifest-path rust_codes/Cargo.toml -p model-gateway
ai-gateway exec company_ai_access -- rust_codes/target/release/model-gateway
cargo test --manifest-path rust_codes/Cargo.toml -p model-gateway
rust_codes/crates/model-gateway/tests/postgres-contract.sh
```

## Returning to the SQLite service

Stop both gateway versions and retain the same registry environment and original private `access.key`. Run `model-gateway export-sqlite /private/rollback/access.sqlite3` with a new destination filename in a private directory. The command takes the registry leases, verifies every row and sealed key against the current PostgreSQL snapshot, and preserves the audit sequence and rate limits. Its report gives table counts, the audit sequence high-water mark and the SHA-256 snapshot digest.

Keep traffic stopped while activating the exported database. Archive the original SQLite database and any journal or WAL files together, then install the verified export as `AI_ACCESS_STATE_DIR/access.sqlite3` with mode 0600 and the original key. Start the SQLite service after the file switch. The export includes enrolments and revocations accepted after the move to PostgreSQL.

## Local benchmark

The harness runs the production Python and Rust HTTP entry points using a disposable Unix-socket PostgreSQL cluster, a TLS directory fixture and a loopback LiteLLM fixture. Each run warms membership and keep-alive connections, then exercises the rate limit, device checks, timestamp writes, envelope validation, HTTP forwarding, attribution and return body. By default, both services take turns on the same CPU and Rust uses one Tokio worker. Add `--all-cpus` to allow both services to use every CPU available to the benchmark and start one Tokio worker per logical CPU. Each round restarts the service. The mock returns one fixed JSON completion. Measurements cover non-streaming gateway overhead.

```sh
uv run --python 3.12 --frozen --no-dev --extra company-ai-access \
  python rust_codes/crates/model-gateway/tests/compare.py \
  rust_codes/target/release/model-gateway --requests 240 --concurrency 8 --rounds 5
```

On the development host, five rounds of 240 calls at concurrency eight gave median throughput of 397.44 requests/s for Python and 2,137.85 requests/s for the Rust-only release. Median per-round p95 latency was 20.601 ms and 9.157 ms respectively. The load generator ran on the same host. Actual model generation, WAN delays, end-user UI timing and production traffic patterns require separate measurements. [Reproduce the benchmark](tests/compare.py)

## Open WebUI browser bridge

The Rust browser listener handles `/api/company-ai/` and `/company-ai/` when started with `AI_ACCESS_ENABLED=true`, the gateway's exact numeric-loopback `AI_ACCESS_BRIDGE_URL` and shared `AI_ACCESS_BRIDGE_KEY`. Give it the raw WebUI host's `DATABASE_URL` and `DATABASE_SCHEMA` for browser control requests. It verifies the incoming human session at the raw host, looks up that same enabled user's unique OIDC subject and derives administrator status from the current host and database role. Device bootstrap and inference retain their separate credential protocols.

For a directly accessed listener the observed TCP peer supplies the client IP. Behind the repository's local reverse proxy, set `RUST_WEBUI_AI_PROXY_PEER=127.0.0.1` on the listener. The proxy must append its observed client to `X-Forwarded-For` on every bridge request. The listener uses only that last address and requires a connection from the configured peer. The gateway checks its inference network policy before any setup, installer, Flutter, device or authenticated operation. Keep the bridge key in the gateway and listener service environments.

The listener serves the WebUI setup page, Flutter files from its `AI_ACCESS_FLUTTER_DIR`, and release files from its `RUST_MODEL_GATEWAY_WINDOWS_DIR`. It streams model responses on the browser socket. The private Visionnaire socket retains its chat-only routing.

```sh
cargo build --locked --manifest-path rust_codes/Cargo.toml -p openwebui-listener -p deployment-cli -p workflow-schema -p model-gateway
uv run --python 3.11 --no-project --isolated --with 'psycopg[binary]==3.3.4' \
  python rust_codes/crates/openwebui-listener/tests/company_ai_bridge.py rust_codes/target/debug/openwebui-listener rust_codes/target/debug/ai-gateway
```

Launch the gateway and listener together with `ai-gateway native run --company-ai-bridge listener gateway`. [Deployment CLI](../deployment-cli/README.md)
