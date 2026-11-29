# AI Gateway in Rust

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

This Cargo workspace contains the model proxy, identity service, browser BFF, chat, Agent, MCP, official document workflow and deployment CLI. Each service can run independently on loopback with the existing PostgreSQL databases, Redis, keys and HTTP formats. On 28 November 2026 the production WebUI extensions, Agent and EIP workers, model gateway, usage API and MCP service switched to the Rust executables. Use `native run --rust-only` to start 11 Rust processes and sign in through a separate stock Open WebUI. Hybrid mode can resume older LangGraph jobs and run site-specific Python Functions.

The stock WebUI document model sends saved, owner-verified attachments to the Rust queue. Its worker groups letters by their source pages, produces PDF and editable Word downloads, and reviews calendar evidence. Repeating a saved turn reuses its job and output receipts. The delegated Agent can also read files and EIP records under the NAS and EIP bindings captured when the job was submitted.

## Architecture and entry points

The crates follow deployable services and shared protocols. Within each service, directories use the same domain names as the original repository. In management-api, identity, BFF and data management each have a directory and a router. Follow the identity routes to change account recovery, or the bff module to change browser sessions. Each crate has its own contract tests in tests. Cross-service cases live in the workspace tests directory. [Identity routes](crates/management-api/src/identity/mod.rs) · [BFF routes](crates/management-api/src/bff/mod.rs) · [Data management routes](crates/management-api/src/db_management/mod.rs)

| Original module | Rust component | Operations |
| --- | --- | --- |
| [examples/company_ai_access](../examples/company_ai_access) | [model-gateway](crates/model-gateway/README.md) · [company-ai-protocol](crates/company-ai-protocol) · [company-ai-assets](crates/company-ai-assets) | Model inference, streaming, device and PKCE enrolment, permissions, network restrictions, installers and key revocation. The protocol covers Chat Completions, Messages and stateless Responses. Use `model-gateway import-sqlite` to preview and migrate older device records offline. |
| [identity](../examples/identity) · [bff](../examples/bff) · [db_management](../examples/db_management) · [deployment/registry](../examples/deployment/registry) | [identity](crates/management-api/src/identity) · [bff](crates/management-api/src/bff) · [db_management](crates/management-api/src/db_management) · [registry](crates/management-api/src/registry.rs) · [gateway-oidc](crates/oidc) | Local credentials and recovery, email verification, Google/Apple sign-in and linking, Keycloak exchange, browser BFF, CSRF, PKCE, proxying and streaming. Administration covers users and groups, tenants and deployments, single-use invitations, sites, cameras and playback authorisation. |
| [examples/ai_usage](../examples/ai_usage) | [ai-usage](crates/ai-usage) | Personal and administrative usage ledgers. Reads LiteLLM one page at a time, restricts visibility by user and group, and aggregates usage and cost. |
| [examples/openwebui](../examples/openwebui) · [identity/adapters](../examples/identity/adapters) | [openwebui-listener](crates/openwebui-listener) · [webui-identity](crates/webui-identity/README.md) | Separate browser and private Visionnaire HTTP/WebSocket listeners serve the document page and chat assets. The Company AI bridge forwards model streams and installers after checking the WebUI session and native permissions. The identity override service uses a verified WebUI session with Keycloak/Visionnaire for provisioning, account management and password changes. |
| [company_agent/api](../company_agent/api) · [openwebui/functions](../examples/openwebui/functions) | [visionnaire-chat](crates/visionnaire-chat/README.md) | The private chat API saves conversations in WebUI, verifies model access, keeps uploads and attachment snapshots under their owner and queues Agent jobs. Stock WebUI can also use the Rust service as an OpenAI-compatible client connection for ordinary models, the company assistant and daily allowance queries. |
| [company_agent](../company_agent) | [company-agent](crates/company-agent/README.md) | Role models, tools, delegation, Office files and command-line access. company-agent-http serves the workbench, continuation and recovery, source previews, downloads, NAS and capacity queries. company-agent-worker holds the exclusive scheduling lock and executes supported jobs natively. The compatibility executor handles the remaining jobs in hybrid mode. |
| [company_mcp](../company_mcp) | [company-mcp](crates/company-mcp/README.md) · [company-netask](crates/company-mcp/netask) | Public MCP and its private authority provide 16 tools, OIDC introspection, personal grants, confirmation and auditing. NAS/EIP queries verify the owner and binding revision. Queued tools also need the corresponding executor. |
| [official_document_workflow](../examples/official_document_workflow) | [document-workflow](crates/document-workflow) · [eip-workbench](crates/eip-workbench/README.md) | Document sources and OCR, checks against source evidence, editable Word files, calendar CSV and EIP format validation, encrypted analysis records, output receipts, scheduling and checkpoint recovery. The workbench provides the user's documents, attachments, manual jobs and calendar preview and confirmation. |
| [examples/deployment](../examples/deployment) · [company_agent/deployment](../company_agent/deployment) | [deployment-cli](crates/deployment-cli/README.md) · [workflow-schema](crates/workflow-schema) | `ai-gateway check`, `exec`, `compose` and `migrate` use the existing TOML sections and Compose projects. `native run` can start an external Open WebUI host alongside the chosen Rust services. `native dev` handles DEV data isolation, role checks, the dedicated gateway and TCP relay. workflow-schema checks or upgrades Agent v6 and EIP v12. identity-schema handles identity v1. |

Inference goes from model-gateway through LiteLLM to the model provider. Browser administration and playback requests use the management-api BFF, which binds the session to the registered deployment origin, tenant and revision. The workbench authenticates with Open WebUI and reads and writes the user's own data through the native services. Model calls use the billing identity verified by the server. Both back ends use the original HTML, JavaScript, CSS and client installation assets.

## Running and testing

Run these build and test commands from the repository root. Validation used Rust 1.93.1. Each service uses its own section of the configuration file.

```sh
cargo build --locked --workspace --all-features --manifest-path rust_codes/Cargo.toml
cargo test --locked --workspace --all-features --manifest-path rust_codes/Cargo.toml
```

Disable Cargo's default features to build the Rust-only release. This excludes the Python executor for legacy jobs and its three embedded modules from the worker. The default build retains `company-agent/python-compat` for installations with existing LangGraph jobs. Use `--all-features` for cross-mode testing.

```sh
cargo build --locked --workspace --no-default-features --release --manifest-path rust_codes/Cargo.toml
```

Full contract testing requires local PostgreSQL tools, Redis, OpenSSL, Poppler, LibreOffice and the repository's Python packages. Office container tests need Docker and the existing eip-office image. Document model contracts use a local python:3.14-slim image or a compatible image selected with EIP_TEST_PYTHON_IMAGE. WebUI start-up tests use bubblewrap to isolate the network. The full worker regression also needs a Python environment with Open WebUI and LangGraph. Run the following as an ordinary user. It uses disposable databases, test keys and loopback fixtures.

```sh
BENCH_AGENT_PYTHON=/path/to/openwebui-env/bin/python \
    /path/to/gateway-validation-env/bin/python rust_codes/tests/regression.py
```

The Rust-only stack test hides this repository's Python services and starts 11 Rust processes alongside a separate stock Open WebUI. It signs in at the public endpoint and submits two turns in one chat to the native worker, checking the previous answer, billing identity, SSE replay and EIP permissions. After the release build, run `python rust_codes/tests/native_only_stack.py --release --no-compat` in the same Python environment as the full suite to also check that the worker binary excludes the three legacy Python modules. The full regression copies just the Rust workspace and static browser assets, removes all Python files and runs an offline release compilation check for all 16 Cargo packages. [Rust-only stack test](tests/native_only_stack.py)

The isolated hybrid regression uses the same group of 12 processes to verify a real WebUI login, the user's EIP workbench and MCP worker readiness. It compares 90 management HTTP method/path pairs and 48 usage administration responses. The calendar suite has 362 tests plus individual comparisons of 200 model decisions and 46 EIP wire formats. Against disposable PostgreSQL, the original gateway identity, recovery, BFF, registry and playback contracts passed 79 tests and 56 subtests. The neighbouring back end's OIDC and BFF passed 68 tests and 11 subtests. The selected Flutter suites passed 61 tests on the VM and the browser-specific case on Chrome, checking CSRF and the absence of a bearer header in the browser. [Service stack test](tests/composed_host.py) · [Calendar compatibility tests](crates/eip-workbench/tests/calendar_contract.py)

Cross-repository identity follows the existing authentication design. Construction-Hazard-Detection uses Keycloak/OIDC. Flutter web uses cookies and CSRF, while native clients use bearer credentials. This implementation scopes a group administrator's pending list to their own tenant, preserves case variants of administrator names and disables local password token issuance when an external authority manages passwords. [Cross-repository authentication contract](../docs/authentication-cross-repo.md)

The Rust CLI can build identity/BFF and Company AI source releases for existing installers. identity-bundle checks the contents, permitted paths and manifest before placing the release in a version directory keyed by SHA-256.

On a new installation, `workflow-schema agent upgrade` and `workflow-schema eip upgrade` create or upgrade each service's tables. Their default `check` command only checks versions. Use `workflow-schema agent init-keys` and `workflow-schema eip init-keys` to create keys for a new environment. Both check private directories, write atomically and require recovery of the original keys if encrypted data already exists. `identity-schema upgrade` handles existing identity tables. management-api supports AUTO_CREATE_SCHEMA for an empty database. The BFF ingress should overwrite Host and X-Forwarded-Proto and append the IP address it observed to the right of X-Forwarded-For.

The Rust deployment CLI can start a group of services from the existing TOML file. Running `native run host listener chat worker eip` starts the host with eip_workbench_host:create_app and lets the separate worker hold the existing scheduling lock. When deployed separately, set RUST_AGENT_EXTERNAL_WORKER=1 on the host. Ordinary WebUI chats must share the RUST_AGENT_PIPE_SOCKET setting with visionnaire-chat. Place it in a mode-0700 directory owned by the service account. Set RUST_AGENT_WEBUI_EVENT_SOCKET on the native worker to the host's RUST_EIP_HOST_SOCKET to update open chats live. [Service names, loopback addresses, reverse proxy and database settings](crates/deployment-cli/README.md) · [Stock WebUI model connection](crates/visionnaire-chat/README.md#rust-model-connection-for-stock-open-webui)

### Runtime dependencies and coverage

- LiteLLM, Keycloak, Open WebUI, PostgreSQL, Redis, Office/OCR engines and live NAS/EIP are external dependencies. The Rust entry points can test the behaviour of these interfaces independently.
- The native worker can continue earlier answers, run sequential and parallel assignments, reuse recorded tool results, and publish files after owner approval. New jobs can use uploads, authorised folders, NAS, EIP and approved read-only MCP tools. Rust can recover selected completed, encrypted LangGraph v31 checkpoints. Drain old jobs with pending graph nodes on their previous executor before switching. [Worker and recovery contracts](crates/company-agent/README.md)
- The Rust-only EIP workbench authenticates directly against stock WebUI and manages temporary and saved EIP accounts, documents and attachments. Deployments with a Python host can retain compatibility mode. document-workflow implements semantic document analysis, source verification, Word generation and paid receipts. [EIP workbench entry points and outputs](crates/eip-workbench/README.md)
- A native worker can execute personally confirmed MCP document analysis. Rust-only confirmation checks the worker lease. Planning and calendar review use the caller’s model allowance. Standalone Rust scans EIP folders hourly, delivers verified PDF and Word files, and imports source-verified events with owner-authorised project sharing and PDF attachments. [Scheduler modes](crates/eip-workbench/README.md#hourly-discovery-and-executor-handover) [MCP configuration and tests](crates/company-mcp/README.md)
- Testing excluded production Google/Apple/Keycloak, live email delivery, production writes to company NAS or EIP, Windows signing and production upgrades.

After cutover, stock Open WebUI handles the browser and sign-in. Rust services handle personal billing, model grants, files, tools and scheduled work. The production device registry was imported from SQLite into a dedicated PostgreSQL database. HTTPS, WebSocket, database and MCP readiness checks passed on the live site. The existing production policy keeps EIP access through MCP disabled. Owner-confirmed paid document analysis was exercised in the isolated end-to-end suite. [Service integration tests](tests/native_only_stack.py)

## Performance

### Non-streaming model proxy

Both normal HTTP endpoints used the same CPU, PostgreSQL, grants and local LiteLLM fixture. The benchmark alternated between implementations over five rounds each, with 240 requests after warm-up per round at a concurrency of 8. The table shows medians across rounds.

| Implementation | Throughput (requests/s) | P95 latency |
| --- | ---: | ---: |
| Python | 397.44 | 20.601 ms |
| Rust release | 2,137.85 | 9.157 ms |

The Rust-only release handled 5.38 times as many requests per second as Python in this run. The previous run measured 3.66 times using the same method. Results include database and permission checks, HTTP forwarding and the response. The upstream returned a fixed answer. [Reproduce the benchmark](crates/model-gateway/tests/compare.py) · [Reproduction instructions](crates/model-gateway/README.md)

The deployed gateway binary was also tested on four CPUs with 64 concurrent requests. Each implementation handled three rounds of 224 requests with an isolated PostgreSQL database and a fixed upstream response. Median round throughput was 204.09 requests/s for Rust and 200.48 requests/s for Python. Median round P95 latency was 738 ms and 789 ms respectively. [Reproduce the benchmark](crates/model-gateway/tests/compare.py)

### Single-turn Agent jobs with persistence

The original Python service stayed running. Each Rust release process started before claiming its sample. Both used the same PostgreSQL instance, user, model request and structured completion tool. For each simulated model delay the test interleaved 40 measurements per implementation after 3 warm-ups. Timing starts at the worker's claim and ends when the database records the terminal state. Queueing and chat delivery are outside that interval.

| Upstream wait | Python v31 P50 / P95 | Rust release P50 / P95 |
| --- | ---: | ---: |
| 0 ms | 122.647 / 142.052 ms | 7.392 / 8.392 ms |
| 100 ms | 229.527 / 280.546 ms | 109.031 / 111.410 ms |
| 1,000 ms | 1,144.054 / 1,240.399 ms | 1,009.999 / 1,018.445 ms |

With a one-second model delay the median job execution time fell by about 134 ms (11.7%). Each job made one identical model request and wrote database records and an encrypted checkpoint. Python stored general LangGraph state. Rust stored state specific to this job type. A separate test measured three-turn delegation below. Real model generation and large OCR batches have yet to be benchmarked. [Reproduce the benchmark](crates/company-agent/tests/worker-contract.sh)

### Three-turn delegation

The coordinator delegates an attachment-free task to the knowledge Agent, receives its report and calls the model again to complete delivery. Each job sends exactly three model requests with matching tool definitions, messages and billed usage after normalising job-specific identifiers. Each group contains 20 samples after 2 warm-ups. Timing uses the same persistence boundaries as the single-turn test.

| Delay per model call | Python v31 P50 / P95 | Rust release P50 / P95 |
| --- | ---: | ---: |
| 0 ms | 320.623 / 404.205 ms | 14.594 / 16.202 ms |
| 250 ms | 1,233.929 / 1,449.648 ms | 773.563 / 835.546 ms |
| 1,000 ms | 3,405.632 / 3,791.663 ms | 3,020.090 / 3,042.633 ms |

With a one-second wait per call the three-turn median fell by 386 ms (11.3%). This includes role assignment, three HTTP round trips and PostgreSQL progress and result writes. The speed-up depends on upstream and downstream services, hardware and workload. [Reproduce the benchmark](crates/company-agent/tests/worker-contract.sh)
