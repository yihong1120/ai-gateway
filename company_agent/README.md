# Company work assistant

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

For installation, testing and release procedures, see the [contributor guide](../CONTRIBUTING.md).

The knowledge role can use read-only MCP tools selected by the administrator. Each source service maintains its tool descriptions, schemas and domain permissions. Enable tools by setting `mcp_servers` and an explicit tool allowlist in the server-side `COMPANY_AGENT_CONFIG` JSON file. The default list is empty. [External tools, personal OIDC identity, schema changes and job recovery](../docs/external-tools.md)

In Open WebUI, select **公司工作助理（文件／Excel／CAD）** to submit a task. View progress, download results and confirm operations in [/agents](/agents). Manage your own EIP and NAS connections in [/connections](/connections).

Submitting a chat immediately returns a job ID and link. The background job continues after you close the page. The workbench supports progress checks, downloads and cancellation. Resources held by a cancelling job are released after cleanup. You can post follow-up questions before the previous job finishes. Jobs read completed answers, verified sources and attachments in order. Official document PDFs also use the persistent background queue. The service records output files individually. On restart it retains generated files and marks running jobs as interrupted without resubmitting them.

The eight roles are coordinator, knowledge, document, data, research, engineering drawing, EIP and reviewer. They use the official `create_agent` and the LangGraph agent loop. The coordinator calls independent subagents through tools. The official ToolNode runs independent delegations and tools concurrently. The current checkpoint version is graph31. Older outputs remain available. Unfinished jobs from before an upgrade must follow the existing version checks before restarting.

The Python worker defaults to four concurrent jobs and runs each person’s jobs sequentially across chats. The Rust-only delegated worker allows two independent named-file reads per person. Set `max_concurrent_jobs`, `max_pending_jobs` and `max_pending_per_user` in the server JSON. Other users get their turn independently of one user's backlog. Shared model and OCR calls have separate concurrency limits. [Deployment settings](../README.md)

On 4 October 2026 the local production configuration allowed eight concurrent company jobs, with up to 1,000 pending overall and 20 per person. The document and EIP limits were eight each, with 16 shared model calls and two OCR calls. Company jobs and document jobs for the same account run in sequence. Provider rate limits require observation under production load.

A failed job does not stop later jobs. After a database disconnection the worker reconnects, preserves outputs and marks jobs that have lost their worker as interrupted. It does not replay model calls or external operations. When NAS is unavailable the assistant reports the limitation and can still process accessible sources such as uploaded attachments.

## Multiple NAS accounts

At `/connections#nas` you can add, name, test, update or remove individual NAS connections, up to 16 per user. Each connects to the administrator's `COMPANY_AGENT_NAS_URL`. Users cannot choose arbitrary servers. A job may read from several bound accounts. For a new job, the server records the versions of all currently available accounts. Folders appear as “connection name / folder”. Each has a distinct internal root so two `home` folders remain independent. Credentials are stored encrypted in `nas_bindings` in `COMPANY_AGENT_DATABASE_URL` using the private `state_dir/nas.key`. The model receives neither passwords nor NAS sessions. Each read-only operation signs in and out using the relevant account. Access is limited by the NAS account's actual permissions. Two WebUI users cannot bind the same NAS account.

Adding an account affects new jobs. Existing and resumed jobs retain their original version lists. Updating credentials or removing a connection immediately invalidates its previous version. An existing job cannot use a different account to access the same path. Other bindings, EIP access and existing private outputs are preserved. Start a new company assistant job to use a new set of sources.

`GET /agents/nas` returns the user's `bindings` list with `binding_id`, name, account, version and availability. It excludes passwords. `POST /agents/nas/bind` accepts optional `label` and `binding_id` fields. Without an ID it adds a connection or updates the same account. With an ID it updates only that user's specified connection. `test` and `unlink` accept `{"binding_id":"…"}`. Choose a connection explicitly when several exist. For a single connection the legacy `{}` remains valid. All operations check verified identity, same-site origin and `X-Company-Action`. Responses are uncached. The limit of one login per user per minute applies across all connections.

Company assistant schema 5 changes the NAS unique key to `(owner,binding_id)`. The upgrade preserves ciphertext and version numbers so existing single-account jobs can reference their original version. Back up PostgreSQL and private keys before upgrading. Older code cannot use the multi-account schema. To roll back, restore the pre-upgrade backup. Changing a version marker alone is insufficient.

## Model routing

**Each agent has a fixed model.** `role_models` sets the LLM, reasoning level and output limit for each role. Unconfigured roles use `model_name`. The coordinator delegates tasks and context and cannot select another agent's model. A role uses its fixed settings across assignments and on resumption. After changing model settings, start a new job or restore the original settings to resume.

`model_profiles` selects auxiliary analysis models for tools such as `understand_image` and `eip_process_attachments`. It leaves the calling agent's model unchanged. You can add profile names. When a list is enabled, the purpose of an auxiliary analysis is an audit label. Omitting the profile uses the default model. Listing a model grants no tool access. Image analysis requires an image-capable model. Unlisted models are rejected and failure does not trigger an automatic retry. [Gemini auxiliary analysis template](configs/config.gemini.example.json)

The system compresses chat history before the coordinator plans, using a low-cost summary default so model selection itself requires no additional call. Older deployments can use `purpose_models`. Legacy routing by auxiliary purpose applies only when `model_profiles` is absent.

`COMPANY_AGENT_CONFIG` points to the server-side JSON file. `model_name` is the fallback for routes without a model and can be overridden by the `COMPANY_AGENT_MODEL` environment variable. The override leaves `role_models` and `purpose_models` intact. Each route supports `model`, `reasoning_effort` (provider default when omitted) and `max_tokens` (default 4096).

- `role_models` covers coordinator, knowledge, document, data, reviewer, research, engineering and eip.
- `purpose_models` covers summary (chat summaries), vision (image interpretation), attachment (EIP attachment analysis) and attachment_plan (planning attachment processing instructions).
- Unspecified routes use the default model. Without an explicit summary route, the summary output limit remains 2048.
- In both the Gemini template and local production configuration, all eight roles use `gemini-3.5-flash-lite` with `medium` and 4096. Summaries use the same model with `minimal` and 2048. [Gemini template](configs/config.gemini.example.json) · [Local production configuration](configs/config.production.json)
- Image and EIP attachment analyses default to Lite. Available Gemini profiles are `lite`, `flash` and `pro`. Use Lite for ordinary work and explicitly select a stronger auxiliary model when needed. The calling role's model stays fixed and failure does not trigger a switch. The `pro` auxiliary profile uses Gemini 4 Argon. A route can select it directly, for example `{"model":"gemini-4-argon","reasoning_effort":"high","max_tokens":8192}`.

EIP attachment analysis passes JSON Schema directly through LiteLLM's native `response_format` and retains source and date validation.

The server fixes `office_execution_mode` when a job is created.

- `flexible` preserves the original hybrid behaviour. The coordinator can calculate directly and generate common Office documents.
- `specialist` limits the hybrid coordinator to searches, reading and combining results. Data handles Excel calculations and generation. Document handles Word, PowerPoint and text. The reviewer runs independent read-only checks.
- Specialist mode requires `structured_completion=true` at initialisation so text replies cannot bypass verification of subtask outputs.
- Each specialist assignment has a unique stable `work_key` and an `outputs` list. Use `outputs=[]` for read-only work, pure statistics or review. The data and document roles can create only listed files, and must return every specified file they actually produce.
- Before dispatch, the database atomically reserves the subtask and filenames to prevent repeated keys, identical tasks or filename collisions. Revise completed outputs with a new key and `revises_assignments`. Complete unfinished work with a new key and `resolves_assignments`. Both must reference the actual earlier assignment IDs.
- Resuming the same native tool call can re-enter its original claim without creating a second assignment. External operations with unknown outcomes are not retried automatically. EIP and CAD retain their own domain contracts.

The general optimisation example and the mixed-model candidate both use specialist mode. Only data uses Argon in the mixed candidate. Production has not been switched. [Optimised example](configs/config.optimized.example.json) · [Mixed-model candidate](configs/config.mixed-candidate.example.json) · [Design, limits and verification](../docs/company-agent-optimization-design-2026-10-17.md)

The data Flash and Argon candidates differ only in the data model name. Replacement testing uses 22 direct data tasks and four complete workflows, holding sources, tools, acceptance criteria and the seven other roles fixed. Candidate files do not imply acceptance or trigger deployment. [Data Flash candidate](configs/config.data-flash-candidate.example.json) · [Model replacement evaluation](evals/README.md#replacing-the-data-roles-model)

All routes use the same verified personal LiteLLM identity and job step budget. Failures do not silently switch models or replay tools. New checkpoints record the model, reasoning level and output limit. After configuration changes, resume a job with its original settings or start a new job. Older jobs without stored routing information cannot resume under new routes. JSON changes apply to the next job. Code updates require a WebUI restart.

For Gemini tools, only `maxItems` is rewritten as descriptive text. Original Pydantic limits still apply before execution. Thinking signatures are retained on calls back to Gemini. Internal tool receipts use unique normalised IDs. Model names must exist in LiteLLM and on the user's key allowlist. These settings affect only the company assistant. The independent official document PDF Pipe has separate model settings.

## Directory layout

```text
company_agent/
├── README.md
├── __init__.py
├── graph.py                 # Official create_agent entry point
├── state.py                 # Job state and reducers
├── config.py                # Configuration contract
├── schemas.py               # Shared base schemas
├── agents/                  # Eight roles, their specs, prompts and tools
├── services/                # File, Office, CAD, research and EIP services
├── runtime/                 # Identity, models, tool execution, billing, storage and recovery
├── api/                     # WebUI Pipe, workbench routes, identity integration and job queue
├── ui/                      # HTML, JavaScript and CSS
├── configs/                 # Configuration templates
├── ops/                     # Administrator deployment and service checks
├── evals/                   # Synthetic tasks and model evaluation
└── tests/                   # Automated regression tests
```

The old module adapters, administrative CLI and one-off SQLite migration tool have been removed. Queries, downloads, resumption and confirmation are available from WebUI.

`api/queue.py` persists and queries jobs. `api/service.py` handles background execution and settings. The workbench uses one query for the list and status. Background jobs share a Store and the database updates model call counts atomically.

`examples/shared/runtime/` provides shared slots, usage attribution, chat observation and transactional connections. The app factory is `examples.openwebui.app:create_app`. Launch it with `ai-gateway exec webui -- python -m examples.openwebui.serve`. Store schema upgrades are in `runtime/migrations.py`. Normal transactions use a bounded shared pool and the worker lease uses a dedicated connection. Chat synchronisation queries transactionally updated versions and an index of pending changes. Receipts for earlier versions cannot consume progress awaiting synchronisation for newer versions.

Edit candidate presets in `configs/presets.json` and generate the full JSON with `python -m company_agent.configs.build`. Add `--check` to detect stale output. The service reads full JSON directly, without expanding inherited settings at runtime. The v28 and v29 examples are in `configs/archive/`. The generator preserves production settings and historical evaluation results.

## Capabilities and limits

| Area | Supported operations |
| --- | --- |
| Files and NAS | Search and read within the user's permissions, verify source versions, read from Synology |
| Office | Draft Word and PPTX documents, edit specified text, read and modify existing Excel workbooks, use limited formulae and charts |
| Images and engineering drawings | Local OCR, image interpretation, DWG and DXF structural analysis, limited DXF drafting and text edits |
| Research | Tavily search, web retrieval, provenance and query time |
| EIP | Query the user's document folders and calendar, analyse attachments, generate documents, prepare events and route changes for user confirmation |
| Job management | Private outputs, review, deduplication, quotas, PostgreSQL checkpoints and recovery after interruption |

The assistant does not execute arbitrary code, resave arbitrary DWGs, certify engineering safety or approve EIP documents. Text and number checks do not establish visual layout quality. Drafts require the company's formal approval process.

The company assistant and hourly automatic EIP document processing have different entry points. A calendar event needs a verifiable date in the source. External writes by the company assistant follow WebUI's authorisation and confirmation process.

## Accounts and billing

The WebUI server verifies the signed-in user. Neither the model nor the browser can specify an owner. Separate subgraphs isolate model context across users, jobs and assignments. Roles share the user's verified LiteLLM billing identity and quota. There is no per-agent allowance or substitution of the document service's quota-exempt key.

PostgreSQL stores jobs and outputs. Encryption covers checkpoint blobs. It does not establish that the entire database is encrypted.

The app lifecycle creates the job service, settings and a snapshot of ordinary model connections. Restart the app after changing deployment settings. Requests and background tasks obtain the job service bound to the app, without a process-global job instance. Failed jobs persist a safe error code and message that remain available after restart. Owners can still download previously generated outputs.

Attachments are written and fsynced in private `.preparing_<UUID>` directories before an atomic rename to the job source directory. The database lock covers capacity checks, deduplication and job registration. A repeated message first checks for an existing job and avoids rewriting files. When a submission's outcome is unknown, sources are retained. Every five minutes the worker checks at most 100 old preparation records. A directory is reclaimed only if it is older than one day, has no active preparation lease and has no corresponding PostgreSQL job. New preparation receipts live in `.pending/<namespace>` separately from long-term sources. Legacy receipts are scanned incrementally. Each pass visits at most 100 entries, including invalid ones, and continues from its previous position. The scanner also checks a 0.1-second time budget between operations. It waits for an in-flight transaction or deletion, and closes its iterator at worker shutdown. Files are retained when the database cannot be queried. Legacy unmanaged directories and registered job sources are excluded from automatic deletion.

Capacity inventory uses PostgreSQL row estimates by default. `rows_kind` distinguishes `estimate`, `unknown` and `exact`. For an exact count, specify the tables, for example `python -m examples.shared.runtime.retention --scope company --exact-table web_jobs`. This option counts rows only. Document cache cleanup previews still use actual candidates. Back up the database, private attachments and checkpoint keys. Keep production data in place when reorganising source directories.

Open WebUI is the authority for chat history and branches. The Pipe reads the user's saved current branch and ignores history, system messages and tool receipts supplied in the request body. The queue stores a snapshot of the current execution input. The LangGraph checkpoint saves the job's summary, tool records, confirmations and resumable state without writing back to WebUI chat history. The coordinator reads branch context. Subagents receive only the current instruction, assignment and necessary summary.

Current attachments appear in `uploads`. Source files from earlier company assistant jobs on the same branch use read-only `history_N` roots. Original attachments are not recopied each turn. A database output is cached privately in its original job directory on first reuse. Later uses verify the hash. Directories from other chats or branches are excluded. Reattach historical files processed by other models if they never entered the company assistant. The entry point uses WebUI's native functions to select the current branch and saved summary while retaining attachment references for the full branch.

When a job starts with chat context at `summary_trigger_tokens` (about 16,000 tokens by default), the official `SummarizationMiddleware` chooses the summary boundary. It retains recent context of about a quarter of that threshold and the latest instruction. Summaries are stored directly in the LangGraph checkpoint. Model and approval resumption reuse completed nodes. Jobs do not split history themselves, cache summaries across jobs or reconstruct compressed history on each call. A new job summarises again where necessary. The conservative text settings in the official approximate token counter differ from LiteLLM billing. Original chat remains in Open WebUI. Summaries use `purpose_models.summary`, the user's billing identity and the job step budget. Provider exceptions propagate without an automatic retry. A call adapter overrides LangChain 1.2.10's default conversion of summary errors into text. There is no custom summary-quality gate. Input is passed without custom truncation and is subject to the provider's context limit. Tool receipts collected after the job starts retain output and review evidence and are excluded from summarisation. Branch input still has a two-million-character limit. Historical conversation does not authorise new external writes.

## Visionnaire chat API

Visionnaire's backend can use the same job queue and personal daily allowance. The Open WebUI host version is 0.13.5. Set `COMPANY_AGENT_VISIONNAIRE_AUDIENCE` in WebUI to the Visionnaire API's Keycloak audience. Set `bff.upstreams.company_agent_chat` in the Visionnaire BFF to WebUI's loopback address. For example, use `WEBUI_PORT=28080` and `COMPANY_AGENT_VISIONNAIRE_PORT=28082` and point the BFF at `http://127.0.0.1:28082/api/visionnaire/chat`. Both listeners share the process and worker. The browser port rejects the chat API and the dedicated port accepts only the chat API. For a single-port deployment, block `/api/visionnaire/chat` and its subpaths at the public reverse proxy. Let the BFF connect directly to the host's loopback address. Browsers use the same-origin `/bff/chat/v1` path and existing CSRF protection. Users need an active WebUI account linked to the same Keycloak account. Creating chats, uploading files and submitting messages require permission to use the company assistant model.

Paths below are relative to `/bff/chat/v1`. Identifiers are UUIDs. The chat list shows only the caller's chats created through this entry point.

| Method and path | Request and response |
| --- | --- |
| `GET /chats?offset=0&limit=50` | Returns `{"chats":[...]}` with `id`, `title`, `created_at` and `updated_at` for each chat. Up to 100 entries per page. Times are Unix seconds. |
| `POST /chats` | Send `{}` or `{"title":"工程週報"}`. Returns the new chat with status 201. |
| `GET /chats/{id}` | Returns the chat and the current branch's `messages`. Each has `id`, `parent_id`, `role`, `content`, `done`, `request_id`, `attachment_ids`, `job_id` and `error`. |
| `POST /chats/{id}/attachments` | Send one file per request in the multipart `file` field. A 201 response includes `id`, `name` and `size`. The limit is 20 MB per file, 20 attachments and 50 MB in total per message. |
| `POST /chats/{id}/messages` | JSON includes a client-generated `request_id`, `content` and optional `attachment_ids`. A 202 response includes `chat_id`, `user_message_id`, `assistant_message_id` and `job_id`. |
| `GET /jobs/{id}` | Returns `status`, `progress`, `answer` and `files` for polling or restoring the result after a refresh. |
| `POST /jobs/{id}/cancel` | Explicitly requests cancellation and returns the current status. Closing a tab leaves the job running. |
| `GET /artifacts/{id}` | Download an output with the owner's session using the same-origin path provided in `files[].url` in the job response. |

Each chat processes one question at a time. After a timeout, resubmit the same `request_id`, content and attachments to retrieve the original job receipt. After a refresh, read the `job_id` from message history. If you have no job ID yet, resubmit the saved original message. Reusing an ID with different content or submitting a new question before the last reply completes returns 409. Model calls use the user's Keycloak `sub` and the `company_agent` tag. Listing chats, reading history, checking status and downloading files make no model calls. For `awaiting_approval`, open `/agents?job={id}` on the configured Open WebUI site to review and confirm. The same page supports jobs requiring explicit resumption.

## Operations

An administrator can explicitly run the following in the source workspace and configured service environment.

```bash
python -m company_agent.ops.deploy_webui
python -m company_agent.ops.smoke_webui
```

The first command backs up and updates the Pipe, model and three application-owned home page entry points. The second performs read-only checks and verifies that invalid requests are rejected. It submits no generation jobs. The separate `deploy_connections` command has been retired. Deployment reads the assistant entry point from the installed `examples.openwebui.functions` package. The Function saved in the database, launcher and package must use the same new paths.

Configuration templates do not overwrite production settings. The deployment configuration determines production authorisation, models and quotas. [Configuration templates](configs/)

## Testing and evaluation

```bash
python -m unittest discover -s company_agent/tests -t .
python -m unittest tests.test_company_webui_entry
node tests/test_company_agent_dashboard.cjs
node tests/test_company_connections.cjs
uvx ruff check company_agent --select F,RUF059
```

Full database tests require `COMPANY_AGENT_TEST_DATABASE_URL`. Each test creates and cleans up its own random schema. Set `COMPANY_AGENT_CAD_TEST=1`, `COMPANY_AGENT_OFFICE_TEST=1` and `COMPANY_AGENT_OCR_TEST=1` to enable the containers and local OCR. A run that skips integrations provides partial acceptance evidence.

Tools under `evals` are for explicitly authorised synthetic tests. Some consume model or Tavily quota. Ordinary regression tests use model and remote service doubles and do not switch automatically to paid runs. [Evaluation examples and limits](evals/README.md)

The official ToolNode runs tool batches in parallel without another batch allowlist, count limit or switch. The old `allow_safe_tool_batches` setting has been removed. The model schedules calls by data dependency, for instance obtaining a source version or attachment handle before using it. Prompts require save requests and completion tools to be called individually. Saving still requires the user's approval, and completion verifies all outputs and review evidence. A batch has no transaction across its tools. An error propagates directly, even if other tools have already finished. LangGraph handles conflicting state updates. Existing job step budgets, service quotas and user permissions still apply.

## Checking evidence across sources

The coordinator chooses the web, authorised NAS files and attachments, EIP and CAD according to the question and can include Excel calculations. Independent tasks can be delegated together. ToolNode calls independent subgraphs concurrently, with separate messages and checkpoints for each assignment. Independent tools within a role can also run in parallel. Dependent checks follow the earlier result, for example finding a drawing on NAS before the engineering role reads its CAD structure. Each question uses only the relevant sources.

Specialists can use `evidence_requests` in their structured completion receipts to request read-only evidence from other sources. The coordinator decides whether to delegate based on the original question. A request grants no permissions and does not run automatically. The final answer identifies sources, versions, conflicts and gaps. If a necessary source is unavailable, the assistant delivers the findings it has and identifies unfinished work. Internal content is kept out of public search. Saving files and writing calendar entries still require confirmation.

Workflow improvements include versioned outputs and historical downloads, delivery specifications before file creation, evidence for statistics and deterministic acceptance checks. The fixed modes are delegated, hybrid and chat, with per-role request timeouts. [Settings, scope and migration](../docs/company-agent-optimization-design-2026-10-17.md)

Use the current version to rerun model replacement acceptance. [Isolated evaluation, failure records and cost reconciliation](evals/README.md)

In graph29, plans that preserve an original workbook first verify the sources and worksheets actually read. Generation and delivery recheck the source SHA. Changes to an original workbook require an actual `edit_spreadsheet` receipt. Unbound statistical placeholders and incorrect mappings for an explicitly specified same-row range are returned for correction before locking the plan. Old checkpoints cannot resume directly under graph29. Owners can still export their existing outputs. [graph29 source and delivery reliability design](../docs/company-agent-reliability-v29-design-2026-10-19.md)

The graph29 Office candidates fix hybrid plus specialist mode and full acceptance checks. They differ only in the data model. These example settings require source bindings and do not deploy, restart or switch production. [Flash configuration](configs/archive/config.office-v29-flash.example.json) · [Argon configuration](configs/archive/config.office-v29-argon.example.json) · [Paid test results and environmental limits](evals/README.md)

The current workspace uses graph31. It checks types for explicit original-workbook edits, recovers from version-chain errors and checks CR, LF and tab input in a single text run. The Flash and Argon candidate configurations differ only in the data model. Production settings do not change automatically. [Architecture, roles and models](../docs/company-agent-reliability-v31-design-2026-10-19.md) · [Flash candidate](configs/config.office-v31-flash.example.json) · [Argon candidate](configs/config.office-v31-argon.example.json) · [Reruns and independent scoring](evals/README.md)

## Company Codex and Claude resource MCP

`company_mcp/` runs an independent ASGI process providing the opt-in `/company-mcp` Streamable HTTP endpoint. It uses the caller's NAS and EIP bindings and the source ACLs. Completing each CLI's native company OAuth grants access by default to all of that user's active bindings. Backend connectors handle passwords. NAS access is read-only. Document analysis and calendar writes still require the user's confirmation on the website. Every resource workspace pins the binding versions. Revocation, suspension or rebinding prevents continued use.

The local implementation and candidate source bundle for this release were completed. Deployment and replacement of the production EXE were separate release steps that had not been performed. [Settings, 16 tools, MCP and model credential boundaries, schema 6 upgrade and release criteria](../docs/company-ai-codex-design.md) · [Stand-alone service verification](../docs/company-mcp-service-validation-2026-11-15.json)
