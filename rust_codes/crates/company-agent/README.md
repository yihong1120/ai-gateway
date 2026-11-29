# Company Agent

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

Run from the workspace. The default model endpoint is `http://127.0.0.1:4000/v1`. Set `--base-url` for a compatible endpoint and supply the caller's own model key in `LITELLM_API_KEY`. The command sends the instruction to the endpoint. If the model asks to read an attachment, it also sends the requested content.

```sh
printf '%s\n' '摘要 note.md 的第一行' | cargo run -p company-agent -- --model my-model --delegate knowledge --attach ./note.md
```

The default mode is chat. Choose a specific role with an option such as `--role reviewer`, or use one `--delegate` per role available to the coordinator. Independent tools in a batch run in parallel. Each role uses its own system prompt. Child roles receive the original task, their assignment and the specified context. The job loads text attachments into memory at start-up. Subject to role permissions, `read_file` and `search_files` read explicitly supplied TXT, MD or CSV files and return source SHA-256 hashes and line numbers. After a filename is authorised, the document role can produce DOCX, PPTX, TXT, CSV or MD, data can produce XLSX, and reviewer can reopen the job's outputs for verification. Use one `--output ./filename` per new file. Existing files are rejected. Files are saved on creation and remain available if the model later fails. This command runs independently of NAS, EIP, public search, CAD, database checkpoints and human approval workflows.

Use `--config routing.json` to pin role models, reasoning levels, output limits and timeouts. This configuration accepts the fields below. The service layer owns sign-in, approval and persistence policy.

```json
{"model_name":"default-model","role_models":{"knowledge":{"model":"reader","reasoning_effort":"low","max_tokens":1024,"request_timeout_seconds":60}},"max_steps":40,"model_timeout_seconds":60}
```

All roles share the job's model-step budget. The CLI sends each model request once, prints the final text and exits with a non-zero status on failure. The integration test uses a loopback model with real HTTP requests, delegation and text reads.

## Workbench HTTP API

`cargo run -p company-agent --bin company-agent-http` serves the existing `GET /agents/jobs`, `GET /agents/jobs/{id}`, `POST /agents/jobs/{id}/cancel` and `GET /agents/artifacts/{id}` at `COMPANY_AGENT_HTTP_LISTEN` (default `127.0.0.1:18091`). It checks the current browser account and role against the administrator's `COMPANY_AGENT_WEBUI_URL` (default `http://127.0.0.1:8080`). Apply the existing Agent schema to the PostgreSQL database selected by `COMPANY_AGENT_DATABASE_URL` and `COMPANY_AGENT_DB_SCHEMA` first. Point the WebUI URL directly at the host service. With EIP_DATABASE_URL or EIP_AUTOMATION_KEY_FILE configured, the service checks document ownership, job and deletion status against the existing encrypted EIP receipts. Without an EIP document catalogue it queries the original WebUI job endpoint.

Writes use the existing `EIP_WEBUI_ORIGIN` and `X-Company-Action: 1` checks. Cancellation updates the persistent queue atomically and drives the existing outbox, notifying the background worker. See the worker deployment conditions below. `tests/postgres-contract.sh` starts disposable PostgreSQL, applies the project migrations and tests permissions across two accounts, cancellation and file verification.

## NAS connections

The Rust Agent can answer questions such as “What is in this presentation?” about a PPTX in the user's authorised NAS folder. For a file over 20 MB and up to 2 GiB, it streams one verified copy to disk and reads slide text in presentation order. Later pages reuse that copy within the job after checking NAS download permission again. The reader omits images, video and speaker notes. The worker allows two large presentations at a time and uses anonymous files on `/var/tmp` with at least 1 GiB of free space beyond the requested file size.

Overlapping reads for the same owner and binding revision share one authenticated DSM session. The worker rechecks each job's grants before the read and before returning its result. The final reader releases the session.

Browsers can list the user's connections with `GET /agents/nas` and bind, test or unlink them with `POST /agents/nas/bind`, `/agents/nas/test` and `/agents/nas/unlink`. Pin the Synology HTTPS identity with `COMPANY_AGENT_NAS_URL`. Administrators may set `COMPANY_AGENT_NAS_CONNECT_URL` to a verifiable HTTPS connection address. The process reads the deployment's `DATA_DIR/company_agent/nas.key` (32 bytes, mode 0600) and uses the existing owner/revision AES-GCM ciphertext and PostgreSQL bindings. A successful test returns the DSM-authorised shared folder names and paths. Input accepts neither a server address nor an arbitrary DSM operation.

This test creates isolated PostgreSQL, a WebUI fixture and a DSM fixture with a temporary CA. It covers same-account login and logout, rate limiting, key format, binding revisions and concurrent unlinking.

```sh
cargo build --manifest-path rust_codes/Cargo.toml -p company-agent --bin company-agent-http
PYTHONPATH=. uv run --python 3.11 --no-project --isolated --with 'psycopg[binary]==3.3.4' --with cryptography \
  python rust_codes/crates/company-agent/tests/nas_contract.py rust_codes/target/debug/company-agent-http
```

## Single model call benchmark

On the same host, a loopback model returned a fixed response to a fixed input. Each implementation warmed up 3 times, then ran 40 times per delay in a randomly interleaved order. Both made 1 model request with a 4096-token output limit, streaming disabled and no retry or fallback.

| Simulated model delay | Python v31 P50 / P95 | Rust in-memory Agent P50 / P95 |
|---|---:|---:|
| 0 ms | 53.926 / 59.837 ms | 0.274 / 0.519 ms |
| 100 ms | 162.400 / 168.692 ms | 100.676 / 100.860 ms |
| 1000 ms | 1062.049 / 1068.909 ms | 1001.356 / 1001.819 ms |

The Python LangGraph execution persisted encrypted PostgreSQL checkpoints, budgets and job results. Including warm-up it wrote 129 jobs, 645 checkpoints, 387 blobs and 129 model attempts. Rust used an already-running release process with in-memory state and made no database writes. Python sent 726 bytes of messages and max_completion_tokens. Rust used a longer coordinator prompt, totalling 15,553 bytes, and sent max_tokens. These figures describe the two measured paths with zero real inference cost. Set BENCH_AGENT_PYTHON to the original project's Python environment and run `tests/agent-ab.sh --runs 40 --warmup 3 --delays 0 100 1000` to repeat the benchmark. [Reproduce the benchmark](tests/agent-ab.sh)


## Persistent background worker

`cargo run -p company-agent --bin company-agent-worker` takes the original scheduler's exclusive PostgreSQL lease. The Rust-only delegated worker can run two independent requests to read named files for one account when two worker slots are available. They can share a chat and reference the same completed answer. Requests that write files, use other workflows or resume interrupted work retain their place and run exclusively for that account. All owners share the configured worker and model limits. Migrate to Company Agent schema v6 before starting it. Normal mode dispatches jobs to native Rust or the v31 compatibility process. Stop the original scheduler before switching and retain private state and keys.

For standalone deployment, use `cargo build --locked --release -p company-agent --bin company-agent-worker --no-default-features`. This binary excludes the legacy Python executor and claims only jobs Rust can complete. The hybrid build uses the default `python-compat` feature. `tests/worker-contract.sh --compiled-native` inspects the release binary, verifies claim order using text and attachment jobs in PostgreSQL, and detects attempts to launch an interpreter.

- New text-only chat jobs use Rust when COMPANY_AGENT_CONFIG sets orchestration_mode to chat, WebUI uses PostgreSQL, DATA_DIR contains a private company_agent/checkpoint.key, and OPENAI_API_BASE_URLS and OPENAI_API_KEYS specify a single model connection. This path accepts original instructions of up to 9,900 characters with no attachments, referenced jobs, bound NAS/EIP accounts or named Office files. Gemini chat converts tool schemas under the original service contract and retains signed tool history from paid calls.
- The native executor checks the current WebUI account and OIDC subject and calls the same complete_job tool with personal billing. It uses the existing job, model-attempt, budget and outbox tables. It stores explicitly recoverable conversations in rust_agent_chat_v1 with AES-256-GCM encryption bound to the owner, job, billing identity and configuration. Failure retains the spent model steps. Interrupted jobs generally require explicit user recovery. Full v31 encrypted LangGraph checkpoints and native checkpoints have their respective executors.
- Run `cargo run -p company-agent --bin company-agent-worker -- --native-only` for native execution. It holds the same exclusive lease and claims compatible work. The workbench can read native results directly. Native mode reclaims expired orphan snapshots using the database namespace, source receipt locks and registration state. Normal hybrid mode handles other job types. `--drain` exits once all currently runnable work finishes.
- A hybrid worker loads the original Python Agent service, role graph and workbench resources at start-up even for text-only jobs. Rust reclaims snapshots when the native executor is available, the private receipt directory exists and both processes derive the same scope from the database connection and source root. Otherwise the existing Python maintenance job handles reclamation. Only one collector starts.
- For the default hybrid mode, use COMPANY_AGENT_GRAPH_PYTHON or `--python` to select an existing Open WebUI/LangGraph environment. Start where the original repository modules are importable. Jobs requiring legacy graph nodes, the full role toolset, attachments or documents use a private child process. It receives just the owner and job ID and reads the original inputs from PostgreSQL. The in-memory Agent timings above describe the CLI path.
- `tests/worker-contract.sh` sets up disposable PostgreSQL, the real WebUI schema and test identities. A loopback model verifies v31 recovery, new native jobs, spent budgets, explicit native recovery, cancellation in progress and permission revocation. Set BENCH_AGENT_PYTHON to a Python interpreter with the project dependencies.

### Persistent jobs with equivalent billing

This test uses the production PostgreSQL job format, a valid WebUI OIDC account, the same model budget and the same completion tool. Both implementations send identical complete JSON, including prompts, tool schemas, identity and options, verified by hash. Each condition has 3 warm-ups and 40 measured runs in random interleaved order. Timing starts at claim and ends when a shared database trigger sees the terminal state. It includes persistence and model accounting and excludes scheduling delays and chat outbox publication.

| Simulated model delay | Python v31 P50 / P95 | Rust persistent chat P50 / P95 |
|---|---:|---:|
| 0 ms | 122.647 / 142.052 ms | 7.392 / 8.392 ms |
| 100 ms | 229.527 / 280.546 ms | 109.031 / 111.410 ms |
| 1000 ms | 1144.054 / 1240.399 ms | 1009.999 / 1018.445 ms |

Every job used one complete_job call to request missing information. Python stored general v31 graph state. Rust stored encrypted state specific to the conversation. Each Rust release process started before its sample was claimed. The Python service stayed running. Use the original Python environment and run `tests/worker-contract.sh --benchmark /tmp/durable-ab.json` to repeat the test. [Reproduce the benchmark](tests/worker-contract.sh)

### Three-turn specialist delegation

For each new job the coordinator delegates to knowledge. The specialist reports with complete_assignment and the coordinator finishes with complete_job. Both use PostgreSQL budgets, the user's identity and encrypted checkpoints. The test compares all three full model requests after normalising only randomly generated per-job tool IDs, then compares all stable public result fields. Each implementation had 2 warm-ups and 20 randomly interleaved measurements per delay. The table measures the whole job across the same boundaries as above.

| Model delay per call (three calls) | Python v31 P50 / P95 | Rust native delegation P50 / P95 |
|---|---:|---:|
| 0 ms | 320.623 / 404.205 ms | 14.594 / 16.202 ms |
| 250 ms | 1233.929 / 1449.648 ms | 773.563 / 835.546 ms |
| 1000 ms | 3405.632 / 3791.663 ms | 3020.090 / 3042.633 ms |

With a one-second wait per model call the median fell by 385.542 ms (11.32%). The upstream fixture ran on loopback on the same development host. The data includes every sample, the build hash and the combined hash of the three model requests. Reproduce it with `tests/worker-contract.sh --benchmark-roles /tmp/roles-ab.json`. [Reproduce the benchmark](tests/worker-contract.sh)

## Administrator capacity and EIP health

`GET /agents/capacity` verifies the administrator role from the original WebUI session and queries queue counts in the current Agent schema. When the original dispatcher runs in WebUI, that process supplies its running job, model, OCR and EIP counts. For a separate Rust worker, set `RUST_AGENT_WORKER_METRICS_LISTEN=127.0.0.1:18094` on the worker and `RUST_AGENT_WORKER_METRICS_BASE=http://127.0.0.1:18094` on company-agent-http. Model and OCR counts belong to the process doing the work. `worker.models` and `worker.compatibility` retain the actual native and compatibility worker values. In native mode `company_agent.mutation_locks` counts locks acquired for workbench writes.

Set `RUST_AGENT_EIP_METRICS_BASE=http://127.0.0.1:18093` on company-agent-http to query the workbench's administrator-only internal endpoint for document-processing resources. The WebUI host reports current EIP, model and OCR admission and scheduler health. The EIP workbench reports running and waiting jobs in `eip.native_manual`. `eip.manual_tasks` totals unfinished manual jobs across both. With both native metrics URLs the capacity API queries the two processes that own the counters. An unreachable configured source returns service unavailable. The administrator endpoint `GET /api/v1/eip/health` returns scheduler, cleanup and outputs status, successes, failures, last heartbeat and retry information.

Use the same Python environment as the NAS contract to run `tests/capacity_contract.py rust_codes/target/debug/company-agent-http` (full test path `rust_codes/crates/company-agent/tests/capacity_contract.py`). The EIP workbench integration test is `rust_codes/crates/eip-workbench/tests/manual_contract.py`.

### Interactive document and Office delivery

WebUI submits the owner's attachments to `official_document_processor` through `company_agent.web_jobs`. For a `kind='document'` job the native worker verifies the chat branch, file versions, model grants and document policy. The reply lists each letter by reference number, with named PDF and editable Word downloads for its main text and attachments. Letters that share an attachment link to the same files. A verified calendar CSV includes a link to preview the import in EIP. An owner can confirm dates derived from the original sources in the same conversation and download the resulting CSV. Each turn checks the current grants and sources. [Document executor](src/bin/dispatcher/document_worker.rs) · [Public WebUI contract](../../tests/native_document_jobs.py)

The company work assistant can create new files in `delegated` and `hybrid` modes. The coordinator records names and content requirements with `plan_delivery` before assigning the work. Validation reopens each draft to check text, worksheet names and order, cell types and values. An independent reviewer must read the current file, and the coordinator must supply every deliverable ID to finish. The owner can download the original bytes at `/agents/artifacts/{id}` and verify their SHA-256 digest. [Office workflow](src/bin/dispatcher/office_delivery.rs) · [Stock WebUI end-to-end test](../../tests/native_office_jobs.py)

Source-bound Excel edits require the original workbook to be read in the same job. The plan pins the root, path, SHA-256 and worksheet order. The editor checks the previous cell value and type, preserves unchanged package members, and removes formula, chart and calculation-chain caches that may have become stale. For newly generated reports, the worker verifies the allowed formulas, runs LibreOffice Calc without network access and reopens the workbook to check the calculated values and chart count. [Workbook edit contract](../../tests/native_workbook_jobs.py) · [Calculated report contract](../../tests/native_report_jobs.py)

### Private sources in delegated jobs

The native worker reads the attachment snapshots registered for the current job and completed jobs in the same WebUI branch. A model uses `uploads/input_1.docx` or `history_1/input_1.docx` as a root and relative path. The instruction supplies the original display names and paths. Readable historical outputs are selected by owner, engine job and SHA-256. Document reading supports PDF, DOCX, PPTX, XLSX, TXT, Markdown and CSV. PNG, JPEG and individual PDF pages can be sent to the configured OCR or vision service.

For a pinned NAS or EIP account, the worker checks the active owner and the saved binding before the model call, at the tool boundary and before publishing the result. The EIP specialist can query a mailbox or calendar, open a calendar item, list attachments and read an attachment. Workbench links use job-scoped handles. New uploads retain the submitted digest. The worker checks a historical snapshot against its registered manifest and records its verified digest in the encrypted checkpoint. [Scoped role execution](src/bin/dispatcher/bound_roles.rs) · [Owned attachment reader](src/bin/dispatcher/bound_uploads.rs)

The EIP specialist can prepare up to four distinct private calendar CSV drafts per job. Preparation saves the CSV, its EIP generation and a replay receipt in one transaction. The reviewer must read the matching CSV version before the coordinator can complete delivery. The workbench previews the draft for its owner, then requires a separate confirmation with the issued token before sending events to EIP. [Draft transaction](src/calendar_drafts.rs) · [Personal preview and confirmation](../eip-workbench/src/calendar.rs)

The EIP specialist can process up to five PDF or Word attachments per batch through the owner's personal model route. The worker verifies the current handles, groups files by EIP document and records each distinct selection and instruction. Each job allows two batches. Repeating the same operation reuses its private files. The reviewer opens the generated Word file and checks the PDF reading against the digest of the exact file delivered. Calendar CSVs use the existing owner preview and confirmation. [Personal EIP processing](src/bin/dispatcher/mcp_analysis/agent.rs) · [WebUI acceptance test](../../tests/native_agent_documents.py)

Uploaded batches record which original files each letter uses. If one attachment requires unavailable OCR, the other verified letters can still produce PDF and Word files. A group with missing context reports a warning and skips calendar generation. Long documents are read in windows with original line and character offsets, and a repeated job can reuse validated reading receipts. [Batch workflow](../document-workflow/src/interactive_batch.rs)

### Execution and recovery by job type

| Job | Scheduling and execution | Recoverable state |
|---|---|---|
| Delegated job with private sources | The native worker reads the registered inputs and offers authorised tools for the assigned role. | Encrypted specialist exchanges, the original source digests, binding pins and persisted tool receipts. |
| New compatible chat | Rust claims the job, verifies WebUI source identity, calls the model, validates complete_job and commits the result. | Owner-bound encrypted state, job budget and sent model attempts in PostgreSQL. |
| Gemini chat | Rust converts the provider tool schema, uses stable tool IDs for the job and returns the thought signature in the next assistant/tool messages. | Restarts reuse the saved signature for recorded feedback. |
| Attachment-free delegated/hybrid job | Rust uses the original model prompts and tool definitions for the mode and role. The coordinator can finish directly or delegate to seven specialists sequentially or in a batch, including repeated roles. Each child runs against the user's budget. Results return in assignment order. | PostgreSQL stores AES-GCM role history, actual model responses, role reports, tool receipts and billed steps. |
| Compatible chat with a long history | Rust applies the original summarisation prompt, threshold, retained tail, summary model selection and budget before the coordinator call. | Successful summaries and billing receipts are persisted first. |
| Invalid structured path from the model | Rust persists tool feedback and spent steps and asks the model to correct the response. Transport errors require manual recovery. | Continues with the same engine job and remaining calls. |
| Delegated/hybrid work requiring extra tools or a division-of-work contract, or a job with active v31 nodes | The Rust scheduler hands execution to a LangGraph child for role orchestration, approvals and tool permissions. New DOCX/XLSX generation and extraction from DOCX/PPTX and plain text use resource-limited Rust child processes. | Existing v31 checkpoints, tool receipts, budgets, approvals and outputs. |
| `mcp_analysis` | The native worker executes personally confirmed document analysis. Hybrid mode uses the existing domain executor. | Binding revisions, personal billing, document outputs and calendar preview. |
| `document` | The native worker processes WebUI uploads and same-chat calendar confirmations. | PostgreSQL stores each file delivery receipt and the pending confirmation for the chat. |
| Ongoing artifact, approval and publication jobs with v31 checkpoints | The compatible v31 executor continues the pending tool step. | Original v31 tool receipts and approval state. |
| v31 saved a terminal result or initial proposal awaiting approval, then stopped before updating the workbench | Rust verifies the owner and engine job and restores the workbench from persisted state. | Retains the result or original proposal. Workbench recovery incurs no additional model call. |
| v31 pure-chat encrypted endpoint committed before jobs.result was written | Rust decrypts AES/EAX channels for the current checkpoint version and verifies the OIDC owner, job ID, completion tool receipt, spent steps and LangGraph endpoint before rebuilding public fields. | Applies to jobs without pending nodes, extra tools/sources/drafts, subtasks or additional paid analysis. Mismatches leave the existing state in place. |

With a PostgreSQL WebUI identity database, the hybrid worker uses the original SDK, per-user grants, model routing, tool schemas and v31 checkpoints. Every company role, summary and personally billed analysis passes its HTTP body to Rust through a private Unix socket. Rust rechecks the claimed job, active owner and unique OIDC subject before connecting directly to the configured LiteLLM. Closing the connection cancels a pending HTTP request. The original SDK receives 429 and other upstream errors directly. Rust limits each request and response to 64 MiB. For personally confirmed MCP analysis, Rust also verifies the job, paid step, operation and source list, MCP client and grant generation, and current EIP binding before each call. Compatibility jobs with other WebUI identity databases use their existing transport. worker-contract.sh prevents the compatibility process from connecting directly to the model fixture and checks a real cancellation disconnect and a single 429 at the upstream.

Attachment-free delegated/hybrid jobs use the production tool catalogue. The delegated coordinator sees seven delegation tools, three delivery-management tools and complete_job. The hybrid coordinator also sees thirteen Office tools. knowledge, data, document, research, engineering, eip and reviewer retain their original tool specifications. Both flexible and specialist office assignments are supported. Configured roots and MCP readers are checked for the individual owner. role_models can route by role, with the original purpose_models and model_profiles policies retained. Tools with a model_profile expose the full catalogue in configured order. Gemini roles use the same provider schema conversion. PostgreSQL stores canonical tool IDs and upstream signatures and combines them when sending to the model. Text history must belong to the same chat, WebUI account and OIDC subject. Referenced jobs must have finished and contain no file or web sources. Roots list uploads and history_N in their original order. Semantic summarisation uses the original personal budget. Resume revalidates previous jobs and sources. The original instruction allows 9900 characters, with a 10000-character limit after adding sources. Jobs requesting Office files can use the native authoring, validation and review flow above.

Rust bills against the same job ID, owner and PostgreSQL budget. Each turn can assign one or more text-only child tasks. Flexible assignment supports work_key, completed/needs_input/blocked child reports, and resolves_assignments referencing an unfinished assignment to the same role. Requests share a model concurrency limit. Each result is separately encrypted with its owner, billing identity, job, policy, parent turn, tool index and billed step, and returned in the order of the coordinator's original tool list. Interruption preserves received responses. Explicit recovery by the owner reuses those responses. Requests still missing a response retry with a new billed step.

Hybrid mode returns file operations, external actions, evidence receipts, physical deliverables, revisions and jobs with unsupported tools to the original v31 graph. If a batch requires the original graph for its requirements or budget, handover takes place before any child model request. If a child has already returned a domain tool, each model response and its assignment ID move to the corresponding node. The native worker processes new scoped jobs with its own authoring, review and approved publication tools. In-flight historical jobs with pending LangGraph nodes require their original executor. Existing single-assignment receipts remain recoverable.

Run `tests/worker-contract.sh --parallel` for differential tests with real PostgreSQL, a loopback model and both job entry points. Cases cover repeated roles finishing out of order, follow-up work by the same role, cold handover, 429, swapped ciphertext, concurrency limits, cancellation and explicit recovery after process termination. Text branches cover short/long histories, the previous turn's answer and job roots, and cold handover with history. Native tests configure a non-existent Python executable.

`tests/role_worker_contract.py` compares the production Python and Rust workers across eight sequential delegations, seven roles and seventeen full model requests, plus all stable public results. Separate cases cover Gemini hybrid mode, cold handover after the second specialist incurs a charge, roles from config.production.json, auxiliary model catalogues and purpose routing, and rejection when a role model or catalogue order changes before handover. These contracts use different jobs from the three-turn benchmark.

Set RUST_AGENT_WORKER_METRICS_LISTEN to a fixed 127.0.0.1 address and port to expose GET /capacity. It reports the scheduler's company and document executions, native model requests and the compatibility process's model, document and OCR usage separately.


### Configured project folders

Each mounted folder in `roots` has a short `name`, an absolute project `path`, a `model_access` setting and lists of WebUI user IDs in `readers` and `writers`. A user needs both model access and a reader entry to search the folder or read a named file. A writer must also be a reader. The submission service records fingerprints for that user’s folder grants. The worker checks those grants, the current configuration and the mounted directory when retrieving content and before another model call.

The document specialist can use `propose_publish` to request a new file in a writable folder. The workbench displays its destination and draft digest and pauses the job. Approval or rejection uses the existing authenticated `POST /agents/jobs/{key}/resume` endpoint. Approval creates the new file without replacing an existing one. Rejection retains the draft. If a process stops between the committed write claim and acknowledgement, the proposal stays in `committing` for manual inspection. Synology shares continue to expose read operations. The public contract exercises these operations against disposable project folders. [Folder acceptance test](../../tests/native_folder_jobs.py)

### External read-only MCP tools

Set each entry in `mcp_servers` to a server `name`, a fixed `url` and the approved `allowed_tools`. The knowledge specialist uses the job owner’s current WebUI OIDC session. Each tool must advertise read-only, non-destructive behaviour. The worker checks the definition again before calling it and records its source and query time. A changed definition produces a tool error. The public test exercises discovery, an SSE result, provenance and a change of permissions. [WebUI and MCP integration test](../../tests/native_federation_jobs.py)
