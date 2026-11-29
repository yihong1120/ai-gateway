# AI Gateway

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

AI Gateway connects LiteLLM and Open WebUI to a company assistant and official document workflows. The [service index](examples/README.md) lists the applications by product. The assistant lives in `company_agent/`, and the standalone MCP service for company NAS and EIP resources lives in `company_mcp/`. The [Rust workspace](rust_codes/README.md) includes its own build instructions and service compatibility notes.

## Production deployment

Production runs the model gateway, usage API, WebUI listener and identity integration, chat, Agent and document workers, EIP workbench and both MCP services as Rust executables. The Rust deployment CLI starts the WebUI service group under systemd. Stock Open WebUI provides the browser interface and sessions. LiteLLM and the OCR engines keep their existing runtimes. The Python compatibility worker is available separately for unfinished legacy LangGraph jobs. [Rust deployment guide](rust_codes/crates/deployment-cli/README.md#rust-only-services-and-standalone-webui) · [Worker compatibility](rust_codes/crates/company-agent/README.md)

The production MCP requires a protected connection to EIP before it can enable EIP tools. This requirement applies to both Rust and Python deployments. [EIP transport requirements](docs/company-ai-codex-design.md)

## Local installation and start-up

Python dependencies are declared in the root `pyproject.toml` and locked in `uv.lock`. CI and Docker use uv 0.9.9. Choose the extras or dependency groups for the service you run. If your deployment tool requires a `requirements.txt`, use `uv export` to generate it from the same lockfile. The [contributor guide](CONTRIBUTING.md#環境與依賴) gives the export command and installation profiles in Traditional Chinese.

From the repository root, create a development environment and activate it in Bash or Zsh on Linux. Copy the configuration template if you do not already have a private configuration. Fill in the credentials, endpoints and database settings for your services before starting them.

```bash
uv sync --frozen --all-extras --python 3.12
source .venv/bin/activate
cp -n config.example.toml config.local.toml
chmod 600 config.local.toml
# After filling in the service settings:
ai-gateway check
ai-gateway compose litellm up -d
```

`config.local.toml` holds the private settings. The contributor guide explains how to [import an existing configuration](CONTRIBUTING.md#環境設定). Open WebUI connects to `http://127.0.0.1:4000/v1` with its configured, restricted virtual key. Development and production have separate environments, databases, keys and budgets. See the [LiteLLM guide](examples/litellm/README.md) for model settings, native services and the development profile.

## Services

- [Service index and installation profiles](examples/README.md) covers identity, the BFF, administration, usage and deployment registration.
- [Company AI devices and CLI](examples/company_ai_access/README.md) covers approval, delivery, renewal and revocation.
- [Company assistant](company_agent/README.md) covers background jobs, tools and the workbench.
- [Company resource MCP](docs/company-ai-codex-design.md) describes the standalone `company_mcp/` service, native OAuth for Codex and Claude, and access to the signed-in user's resources. The service is disabled by default.
- [Official document workflows](examples/official_document_workflow/README.md) covers document analysis, output and EIP integration.
- [Open WebUI integration](examples/openwebui/README.md) describes the host entry point and Functions.
- [Local inference](examples/litellm/README.md#local-inference) and [OCR 1.6](docs/paddleocr-vl-service.md) cover GPU services and backend settings.
- [Deployment and validation](examples/deployment/README.md) covers tests, release bundles and isolated resources.

Once the development environment is installed, run the same offline checks as CI.

```bash
uv run --frozen --all-extras python -m examples.deployment.tools.validate
```

`examples/litellm/config.yaml` defines models, prices and policies. Design and operating notes are in `docs/`. Experiments write to the Git-ignored `artifacts/` directory. Historical measurements describe the host at the time of the experiment. The old TabbyAPI, OCR 1.5/PP-OCR fallback and completed model-retirement tools have been removed. The current launch configurations live alongside their respective products.

## How the agents work together

The coordinator selects specialists for each task. Independent tasks can run in parallel, while dependent tasks pass from one specialist to the next. If the reviewer requests changes, the coordinator arranges the revision. The server configuration determines which tools are available and when review is required.

```mermaid
flowchart LR
    UI["Open WebUI<br/>Identity and task"] -->|Authorisation and queueing| C["Coordinator<br/>Plans and delegates as needed"]

    subgraph Specialists["Specialist agents"]
        K["Knowledge<br/>Attachments, NAS and MCP"]
        E["EIP<br/>Documents and calendar"]
        S["Research<br/>Search and citations"]
        D["Documents<br/>Word and PowerPoint revisions"]
        A["Data<br/>Excel charts and statistics"]
        G["Engineering drawings<br/>CAD and 2D drafts"]
    end

    C --> K
    C --> E
    C --> S
    C --> D
    C --> A
    C --> G
    K --> M["Coordinator<br/>Checks sources and deliverables"]
    E --> M
    S --> M
    D --> M
    A --> M
    G --> M

    M -->|Independent check required| R["Reviewer<br/>Read-only check"]
    R -.->|Revision required| M
    R -->|Approved| O["Response and private downloads<br/>Actions awaiting confirmation"]
    M -->|No review required| O

    classDef entry fill:#eef2ff,stroke:#6366a0,color:#1f2937
    classDef agent fill:#edf8f0,stroke:#4b8b62,color:#1f2937
    classDef review fill:#fff5df,stroke:#b58a31,color:#1f2937
    class UI,O entry
    class C,K,E,S,D,A,G,M agent
    class R review
    style Specialists fill:#f8fafc,stroke:#b8c5d6,color:#334155
```

Each role uses its configured model through LiteLLM. PostgreSQL stores the queue, checkpoints and results. A reviewer checks the content. The user still previews and confirms controlled file saves and calendar writes in the workbench. See the [company assistant guide](company_agent/README.md) for roles and configuration.

## Architecture and runtime behaviour

Each application owns its resources. PostgreSQL leases govern background jobs. The Rust company assistant can read two independent named files concurrently for one account. Jobs that can change data run in order for that account. On restart, workers preserve completed results, actions awaiting confirmation and operations with an unknown outcome separately, so external operations are not replayed. The [architecture guide](docs/runtime-refactor.md) covers concurrency limits, data consistency and cancellation. Each product guide describes its settings and operating limits.
