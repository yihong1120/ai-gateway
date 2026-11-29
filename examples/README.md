# Services and integrations

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

Deployable applications and integrations are grouped by product under `examples/`.

| Directory | Responsibility | Entry point |
| --- | --- | --- |
| [company_ai_access](company_ai_access/README.md) | AI device enrolment, authorisation and inference | `examples.company_ai_access.app:create_app` (factory) |
| [ai_usage](ai_usage/README.md) | Personal and administrative usage queries | `examples.ai_usage.app:app` |
| [db_management](db_management/README.md) | Account, tenant, group, site and deployment management | `examples.db_management.app:app` |
| [identity](identity/README.md) | Users, sign-in, tokens, sessions and shared authentication resources | Used by the service during its lifespan |
| [bff](bff/README.md) | Browser sign-in, sessions and proxying | Mounted in the management application |
| [deployment](deployment/README.md) | Deployment tools and registration service | The management application mounts `registry/` |
| [official_document_workflow](official_document_workflow/README.md) | Official document analysis, exports, EIP workflows and acceptance tests | Installed when WebUI is assembled |
| [litellm](litellm/README.md) | Model proxy settings, environment templates, version locks and deployment tools | `ai-gateway compose litellm up -d` or the native foreground command |
| [litellm/local](litellm/README.md#local-inference) | Generic vLLM container and native backend settings | `ai-gateway compose local-model up -d`, `local/vllm.example.yaml` |
| [openwebui](openwebui/README.md) | WebUI application assembly and Function entry points | `ai-gateway exec webui -- python -m examples.openwebui.serve` |
| [shared](shared/README.md) | Configuration, cross-product runtime and host adapters | `examples.shared.config`, `runtime`, `host` |

The management and usage services separate `routers`, `schemas` and `services`. The AI access service also has `storage`, `adapters`, `protocols` and `cli`. Shared identity models are grouped by domain in `identity/models`. All services use one metadata registry.

## Code and data

| Location | Responsibility |
| --- | --- |
| `routers/`, `adapters/` | Validate protocol inputs, obtain a trusted identity and adapt host calls and responses |
| `services/`, `application/` | Implement business rules, transaction boundaries, job coordination and explicit success or partial-success results |
| `schemas/`, `domain/` | Define data contracts and pure computations, validating external data before it enters the workflow |
| Root `config.local.toml` | Private process settings, read once and passed on by service section |
| Product YAML and public templates | Model catalogues, routing policies and backend options maintained by the relevant product |
| `deployment/`, `evals/` | Deployment and acceptance tools that perform external operations only when explicitly run |
| Root `artifacts/`, `test_outputs/` | Generated release bundles, runtime data and reports, all ignored by Git |

Each product creates the directories its responsibilities require. Cross-service operations use `examples.shared.config.read_services(...)` to read one configuration snapshot. Each service receives its own environment and keeps its administrative keys private. `examples.deployment.dev.files.save` writes generated development files atomically. Initial creation of encryption keys has its own procedure.

The shared configuration module reads and validates TOML and selects the settings for each service. `examples.deployment.cli` implements start-up, Compose and importing legacy settings through the `ai-gateway` command. Services check database capacity in the transaction that changes the data. Routes delegate writes to those services. Document outputs identify each confirmed file and record partial failures and unknown outcomes separately, preserving completed work.

## Installation and start-up

The [contributor guide](../CONTRIBUTING.md) lists installation profiles, tests and release procedures. Prepare the service environment, fill in its section in the root `config.local.toml`, then run the entry point using `ai-gateway exec <section> -- <command>`. Uvicorn loads the FastAPI applications. Company AI uses an application factory, and WebUI supplies its own serve module.

Each entry point uses its service's existing database, SSO, Redis and permission settings. The package move preserved table names, API paths, database schemas and credentials.

Use the namespaces in the table above. The former `gateway_services.*` namespace has been removed, and all ORM models share one registration path. The BFF entry point is `examples/bff/proxy.py`. Running `python -m examples.bff.deployment <stage>` produces the complete identity/BFF source bundle and a manifest with a hash for each file. Generated files go into the Git-ignored `artifacts/identity-services`. Deployment scripts specify the destination on the remote host.

Document and calendar tools live in the official document package. Use `python -m examples.official_document_workflow.cli.prepare_calendar_csv` for CSV conversion. See the [acceptance tools](official_document_workflow/evals/README.md) for local documents and EIP attachments, and the [runtime design](../docs/runtime-refactor.md) for the underlying architecture.

## Deployment tools

Product-specific tools live in each product's `deployment/` directory. The [deployment guide](deployment/README.md) covers the shared development environment, validation and release archives. Docker builds and container assembly use the root `Dockerfile`, `docker-compose.yml` and `.dockerignore`. Each product maintains its native configuration files. Run `python -m examples.bff.deployment artifacts/identity-services` to build the BFF bundle.
