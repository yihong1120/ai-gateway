# Open WebUI account synchronisation

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

This service implements the six company-owned browser account routes. The raw Open WebUI host authenticates the incoming session and owns cascading deletion of its local records. Keycloak verifies current credentials. The configured Visionnaire management service owns its existing `/internal/openwebui/users` contract. Identity and password requests use an encrypted OAuth session belonging to the verified WebUI owner. The service uses the existing WebUI schema and refresh lock and sends only a server-held Keycloak access token to Visionnaire.

Set `DATABASE_URL`, `WEBUI_URL`, `OPENID_PROVIDER_URL`, `OAUTH_CLIENT_ID`, `OAUTH_CLIENT_SECRET`, the existing `OAUTH_SESSION_TOKEN_ENCRYPTION_KEY` or `WEBUI_SECRET_KEY`, and the same `REDIS_URL` and `REDIS_KEY_PREFIX` as the raw host when Redis is configured. The override service uses a loopback-only listen address. Point `COMPANY_AGENT_WEBUI_URL` at the raw third-party host running without the company's identity overrides. `RUST_VISIONNAIRE_IDENTITY_BASE` defaults to `http://127.0.0.1:8005`.

```sh
COMPANY_AGENT_WEBUI_URL=http://127.0.0.1:28080 RUST_WEBUI_IDENTITY_LISTEN=127.0.0.1:18083 webui-identity
RUST_WEBUI_HOST_PORT=28080 RUST_WEBUI_IDENTITY_BASE=http://127.0.0.1:18083 openwebui-listener
```

After a password change the service rotates WebUI's persisted session stamp and clears pending MFA challenges. WebUI rejects the previous stamp for both HTTP and Socket.IO activity. An idle socket closes when the host next validates its credentials. The current raw third-party host exposes its immediate all-socket disconnect operation only to administrators.

Run the executable contract test against disposable PostgreSQL and Redis, loopback TLS Keycloak and the two HTTP upstream fixtures.

```sh
cargo build --manifest-path rust_codes/Cargo.toml -p webui-identity
uv run --python 3.11 --no-project --isolated --with 'psycopg[binary]==3.3.4' --with cryptography \
  python rust_codes/crates/webui-identity/tests/http_contract.py rust_codes/target/debug/webui-identity
```
