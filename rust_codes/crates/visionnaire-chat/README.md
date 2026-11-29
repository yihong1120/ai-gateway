# Visionnaire chat

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

The Rust service exposes the eight existing methods under `/api/visionnaire/chat/v1`. It validates RS256 Visionnaire bearer tokens against the active WebUI OIDC provider, resolves a unique enabled WebUI owner, checks function/model grants and stores conversations in the host's existing PostgreSQL chat tables. Submission freezes the same owner, billing subject, inputs, NAS/EIP account revisions and history consumed by the company-agent queue. Work completion, chat publication and orphan reconciliation require a compatible worker.

The process reads the existing WebUI and company-agent environment including `DATABASE_URL`, `DATA_DIR`, `COMPANY_AGENT_DATABASE_URL`, `EIP_DATABASE_URL`, `OPENID_PROVIDER_URL`, `COMPANY_AGENT_VISIONNAIRE_AUDIENCE`, `OPENAI_API_BASE_URLS` and `OPENAI_API_KEYS`. Set `DATA_DIR` to the actual WebUI directory. Start it with the existing PostgreSQL schemas already migrated and the same local file mounts and access-control configuration as WebUI. Use the WebUI `STORAGE_PROVIDER` setting to select local, S3, GCS or Azure storage. Cloud uploads persist the provider URI in the WebUI file table. Submission resolves an attachment by its verified owner, room and file ID, reads the object from the configured bucket or container and checks its size and recorded SHA-256 before publishing a private job snapshot.

For S3 the service uses `S3_BUCKET_NAME`, `S3_KEY_PREFIX`, `S3_REGION_NAME`, `S3_ENDPOINT_URL`, `S3_ADDRESSING_STYLE`, `S3_USE_ACCELERATE_ENDPOINT`, `S3_ENABLE_TAGGING` and the WebUI or AWS access credential settings. For GCS it uses `GCS_BUCKET_NAME` and `GOOGLE_APPLICATION_CREDENTIALS_JSON` or the object-store library's Google credential discovery. For Azure it uses `AZURE_STORAGE_ENDPOINT`, `AZURE_STORAGE_CONTAINER_NAME` and `AZURE_STORAGE_KEY` or managed identity. For custom Azure endpoint hostnames set `AZURE_STORAGE_ACCOUNT_NAME` to the account used to sign requests. The tests run all four modes, using loopback TLS emulators and synthetic identities. Production cloud credentials and identity chains require verification in their deployment.

Configure the browser and private listeners separately. For example, when the raw Open WebUI host is listening on port 28080, run the Rust services with the following settings in addition to their normal environment.

```sh
RUST_VISIONNAIRE_CHAT_LISTEN=127.0.0.1:18082 visionnaire-chat
WEBUI_PORT=8080 COMPANY_AGENT_VISIONNAIRE_PORT=28082 \
  RUST_WEBUI_HOST_PORT=28080 RUST_WEBUI_PRIVATE_HOST_PORT=18082 openwebui-listener
```

In the management BFF environment, set `BFF_CHAT_API_URL=http://127.0.0.1:28082/api/visionnaire/chat`. Only the private listener forwards `/api/visionnaire/chat` to the native service. Both Rust processes bind to loopback. The user-facing BFF route continues to be `/bff/chat/v1`.

From the repository root, build and exercise the normal binary against a disposable PostgreSQL cluster, TLS OIDC service, owner/model grants and the original queue migrations.

```sh
cargo build --manifest-path rust_codes/Cargo.toml -p visionnaire-chat
PYTHONPATH=. /path/to/gateway-validation-env/bin/python \
  rust_codes/crates/visionnaire-chat/tests/http_contract.py rust_codes/target/debug/visionnaire-chat
```

The stock WebUI model connection can also serve `official_document_processor`. Grant read access to an active, administrator-owned document model. Put `RUST_EIP_DOCUMENT_VALVES_FILE` and `OFFICIAL_DOCUMENT_LITELLM_API_KEY` in the deployment's `[webui]` section when using a fresh host. Chat reads the settings and the worker uses the model credential. Both processes must see the same local upload directory. The provider resolves files from the signed-in user's saved message. With attachments it queues the fixed document export. A reply without attachments can select a deadline from an existing, unexpired reminder in that chat. Repeating the same saved turn retrieves the original job and its downloads.

## Rust model connection for stock Open WebUI

During streaming, the chat shows the current job stage. Queued jobs show how many of the same user's jobs are ahead. Large NAS presentations report the percentage of file bytes received, followed by a separate slide extraction stage. Refreshing the chat retrieves the stored status and answer.

This connection was tested through the ordinary chat interface in Open WebUI 0.13.5. Stock WebUI provides sign-in and chat. Rust lists models, serves ordinary and streaming responses, queues jobs and executes them. Use `native run --rust-only` with `chat`, `worker` and `listener`. When starting the binaries directly, set `RUST_WEBUI_NATIVE_MODELS=true` and `RUST_AGENT_NATIVE_ONLY=true` on chat and start the worker with `--native-only`.

1. Add a server-side OpenAI-compatible connection in stock WebUI. Use `http://127.0.0.1:18082/v1` for the URL and a dedicated random API key of at least 32 printable non-space ASCII characters. Keep the key only on this connection and in `RUST_WEBUI_PROVIDER_KEY` on Rust chat.
2. Add the JSON below to the connection's custom headers. WebUI fills in the variables from the signed-in user and current chat. Rust uses these IDs to recheck the account, model grants and saved conversation branch.
3. As a WebUI administrator, create or verify the active `company_work_assistant` model and its read grants. An active administrator must own every model resource on the native connection. Use the WebUI model management page or `POST /api/v1/models/create`. Use the corresponding ID on this connection for the model ID. `base_model_id` may be null. On a stock installation using the native provider, set `ENABLE_FUNCTIONS=false` on the WebUI host. Keep the existing document Pipe record active so the native document worker can verify its policy and the revision of existing jobs. The Rust worker and chat service's `OPENAI_API_BASE_URLS` and `OPENAI_API_KEYS` must point to the actual LiteLLM and its standard user billing key.
4. For the daily allowance, set `RUST_WEBUI_USAGE_FUNCTIONS=1` on chat, supply the read-only usage settings below, and enable and grant access to `my_daily_usage`. To use billing identities verified by Rust for ordinary chat, list comma-separated LiteLLM model IDs in `RUST_WEBUI_BILLED_MODELS` and retain existing WebUI model access grants. With the stock administrator access override enabled, an administrator can also use a listed upstream model that has no saved workspace record. A disabled model stays unavailable. Ordinary users need an active, administrator-owned model and read access. Expose those models only through this connection to keep verification on the request path. If the original budget Filter used a custom `oidc_provider`, set chat's `RUST_WEBUI_BILLING_PROVIDER` to the same name (default `oidc`). Ordinary models recheck personal allowance against that provider and support SSE, Chat Completions sampling and tool formats.

```json
{
  "X-Company-WebUI-User": "{{USER_ID}}",
  "X-Company-WebUI-Chat": "{{CHAT_ID}}",
  "X-Company-WebUI-Message": "{{MESSAGE_ID}}",
  "X-Company-WebUI-User-Message": "{{USER_MESSAGE_ID}}",
  "X-Company-WebUI-Task": "{{TASK}}"
}
```

The assistant reads instructions from messages saved on the server. Chat and supported delegation modes can continue from that user's completed text jobs in the same conversation. Accepted jobs continue after disconnection. Using Stop in the stock WebUI chat cancels your queued and running company-assistant jobs in that conversation. The workbench can also cancel one selected job. Resending the same unmodified message returns the same job. Before queueing, Rust-only mode checks worker readiness, history sources, account bindings and supported job types. Older queued jobs keep their order. [Cross-service test](../../tests/native_only_stack.py)

## Open WebUI Company Agent Pipe

Set RUST_AGENT_PIPE_SOCKET in the raw Open WebUI host and visionnaire-chat to the same absolute socket path inside a directory owned by the service account with mode 0700. Run the raw WebUI using the eip_workbench_host:create_app factory under crates/eip-workbench/host. The installed company_work_assistant Pipe calls its local function ABI. Rust checks the current host account, unique billing subject, model grants, saved chat branch and attachment owner before freezing the job. The private socket also serves the observer for an accepted job. Closing a chat response leaves the accepted work in the queue. The ordinary browser TCP listener has no handler for the private submit and observe operations.

## Daily usage Pipe and budget Filter

Set `RUST_WEBUI_USAGE_FUNCTIONS=1` and `RUST_AGENT_PIPE_SOCKET` on both the raw WebUI host factory and the Rust chat service. Use the same absolute socket path and service account as the Company Agent Pipe. Start the native service through `ai-gateway native run chat` or its ordinary binary. Keep the signed-in WebUI host and its installed Functions enabled. The factory recognises the repository's stock `my_daily_usage` and `keycloak_subject_budget` by ID and stored source when WebUI loads them. Custom Function source continues through the normal host loader.

The Filter resolves the authenticated WebUI user and selected `oidc_provider` valve against the current database link, rejects ambiguous or conflicting billing identities, and sets the existing request object's `user` field. The daily Pipe requires an enabled user and daily-usage model grant, including inherited group grants. It renders the Rust personal ledger using the WebUI installation's `LITELLM_USAGE_BASE_URL`, restricted `LITELLM_USAGE_READER_KEY`, `LITELLM_DAILY_BUDGET_USD`, and `AI_USAGE_LOCAL_MODEL_NAMES`. It queries Taipei's current day, checks pagination up to ten pages and reports incomplete results without displaying a balance. Those private socket operations accept only the authenticated host's owner ID and the inlet's accounting fields. The public AI usage API continues to use its own OIDC and administrator grants.

The contract runs the installed Open WebUI package's dynamic Function loader, host database migration, real account lookup, protected Unix socket and an isolated LiteLLM spend fixture. It compares the rendered report with the Python reference.

```sh
cargo build --locked --manifest-path rust_codes/Cargo.toml -p visionnaire-chat
PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=. /path/to/openwebui-env/bin/python \
  rust_codes/crates/visionnaire-chat/tests/usage_functions_contract.py rust_codes/target/debug/visionnaire-chat
```
