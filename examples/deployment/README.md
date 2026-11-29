# Shared deployment tools

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

The deployment registry API lives in [registry/](registry/README.md). This directory contains shared infrastructure configuration, diagnostics, development environments and archive tools. Each service keeps its own deployment tools alongside its product code.

Run the tools from the repository root with the established environment isolation, permissions and pre-deployment checks. `examples.deployment.cli` provides `ai-gateway check`, `exec`, `compose` and `migrate`. You can also use `python -m examples.deployment.cli`. Applications read TOML settings and select the values they need through `examples.shared.config`, independently of Docker or export tools.

| Function | Location |
| --- | --- |
| Deployment registry, enrolment code redemption and signing | `registry/`, mounted by the management application |
| Production deployment, upgrades and verification for Company AI | `examples/company_ai_access/deployment/production/` |
| Windows builds, certificates and signing for Company AI | `examples/company_ai_access/deployment/windows/` |
| BFF deployment artefact built from a single source | `examples/bff/deployment.py` |
| Usage data repair and restoration | `examples/ai_usage/deployment/` |
| Native LiteLLM YAML, version pins and deployment settings | [LiteLLM](../litellm/README.md), with development initialisation in `dev/setup.py` |
| WebUI start-up and Function entry points | `examples/openwebui/` |
| Standalone company resource MCP | `company_mcp/`, launched with `python -m company_mcp.serve` |
| Nginx, systemd and PostgreSQL configuration | `nginx/`, `systemd/`, `postgres/` |
| Cross-service performance and output diagnostics | `diagnostics/` |
| Docker builds, service profiles and build-context allowlist | Root `Dockerfile`, `docker-compose.yml` and `.dockerignore` |
| Native document OCR configuration and PaddleX API | `examples/official_document_workflow/deployment/ocr/` |
| Shared development environment | `examples/deployment/dev/` |
| Workspace validation and archive verification | `tools/` |
| Historical validation snapshots and release files | `examples/deployment/archive/` |

The former top-level `deploy/` and its entry points have been removed. Private configuration, state directories and release locations on production hosts follow the existing conventions. Service entry points are managed separately from deployment tools run from a checkout. The wheel excludes historical releases, development snapshots and deployment staging files.

## Docker entry points

Start in the repository root. For each profile, the CLI reads that profile's central settings and passes them to the same `docker-compose.yml`. It neither mounts the complete private TOML in the container nor loads the old `.env`.

| Profile | Purpose and configuration source |
| --- | --- |
| `litellm` | LiteLLM proxy, `[litellm]` |
| `local-model` | General-purpose vLLM, `[local_inference]` and private native YAML |
| `ocr` | vLLM OCR backend, `[ocr]` and private native YAML. The PaddleX API runs separately |
| `files` | Explicitly enabled file service, `[fileserver]` |
| `dev-db` | Isolated development PostgreSQL managed by development setup, using the fixed project `ai-gateway-dev` |
| `images` | Build worker images without service credentials |

```bash
ai-gateway compose litellm up -d
ai-gateway compose local-model up -d
ai-gateway compose ocr up -d
ai-gateway compose images build
```

Each target in the root Dockerfile installs its own runtime. The targets are `management-api`, `company-office`, `eip-office`, `company-cad` and `eval-preview`. To build individual images, run:

```bash
docker build --target eip-office -t ai-gateway/eip-office:1 .
docker build --target company-office -t ai-gateway/company-office:1 .
docker build --target company-cad -t ai-gateway/company-cad:1 .
```

The workflow launches an ephemeral Office or CAD container with private input and output for each job. These containers have networking disabled, a read-only root filesystem and restrictions on permissions and resources. Jobs do not share a persistent worker or data volume. For multiple instances, select a project with `ai-gateway compose --project NAME PROFILE ...`. Moving the source does not recreate containers or switch a host service. Verify the original project, volumes and settings before switching an existing deployment.

## systemd and host processes

The root Compose configuration manages containers. Templates for host processes are in `systemd/`.

| Template | Process and scope |
| --- | --- |
| [openwebui.service.example](systemd/openwebui.service.example) | Open WebUI and application assembly, user service |
| [paddleocr-vl16-api.service.example](systemd/paddleocr-vl16-api.service.example) | PaddleX `/layout-parsing` API, user service that waits for the OCR vLLM backend |
| [ai-gateway-ai-usage.service.example](systemd/ai-gateway-ai-usage.service.example) | Read-only usage API, user service |
| [company-ai-access.service.example](systemd/company-ai-access.service.example) | Company AI device authorisation and proxy, system service |
| [company-mcp.service.example](systemd/company-mcp.service.example) | Standalone MCP ASGI process, system service with minimal dependencies, a dedicated user and its own settings |

Set each service's Python executable, working directory and writable paths for the deployment. Remove `.example` from the filename and install it in the appropriate user or system scope. WebUI runs its canonical launcher directly, without a separate EIP `ExecStart` drop-in. Native LiteLLM has a [foreground command](../litellm/README.md#starting-litellm). The private inference endpoint uses a [server include](nginx/local-inference-upstream.conf.example) in the existing Nginx service.

Development tools generate their own units from isolated configuration and state. The CRL installer generates its own periodic service and timer. The existing isolation, lifecycle and signing contracts apply. Repository templates and generators describe the source configuration. Reorganising source files does not modify, disable or restart installed host services.

## Common commands

```bash
python -m examples.bff.deployment artifacts/identity-services
python -m examples.deployment.dev.run --help
python -m examples.company_ai_access.cli.release --help
python -m examples.deployment.tools.verify_archive
```

See the [development site guide](dev/README.md) for the full development procedure and the product deployment directories for production operations. If an existing systemd user unit has an `ExecStart` pointing to the old `deploy/dev/run.py`, change the path to `examples/deployment/dev/run.py` and retain its Python executable, working directory and service arguments.

## Archive

`archive/dev` holds one-off validation snapshots. `archive/releases` holds original release packages, signatures and hash files. Git ignores these local archives. Version control contains the archive guide and `archive/integrity.json`. The files were moved byte for byte, preserving embedded paths, manifests and signatures. Old paths in historical JSON evidence describe the execution location at the time. Use the directory mapping here to locate the file. The manifest records SHA-256 digests from the move and can be checked using the verification command above. Current services run independently of the archive copies.

A clean checkout needs no archive files. Normal validation checks manifest format and paths, then reports archive content verification as skipped. For a historical audit, retrieve the files from the original release attachments or existing offline backups, preserving the `dev/` and `releases/` directory structure. No automatic download source is configured.

```bash
# Check the version-controlled manifest without reading the local archive
python -m examples.deployment.tools.verify_archive --manifest-only
# Check the local archive strictly. Any missing file or digest mismatch fails the check
python -m examples.deployment.tools.verify_archive
# Check an archive restored outside the repository against its version-controlled integrity.json
python -m examples.deployment.tools.verify_archive --archive-dir /private/ai-gateway-archive
# Require archive verification during full validation
python -m examples.deployment.tools.validate --with-archive
python -m examples.deployment.tools.validate --archive-dir /private/ai-gateway-archive
```

See the [archive guide](archive/README.md) for retrieval instructions and directory layout.

## Full offline validation

See the [contributor guide](../../CONTRIBUTING.md#離線驗證) for installation profiles and the validation command. CI and local runs use the same `examples.deployment.tools.validate` entry point.

Run the validator as an ordinary user in the current Python environment. It requires the PostgreSQL server tools, Redis server, Node.js and `uv`. It creates, stops and cleans up a temporary PostgreSQL cluster and overrides the test DSN in child processes. Service credentials and databases stay outside the validation environment. The old Word MCP integration and manual scripts have been removed. When the native Codex CLI is installed, a local mock upstream exercises a complete tool round trip. The report lists cases skipped because of missing tools or platform support separately from passes.

Checks include Ruff, generated files and the lockfile, the archive manifest, two full unittest suites, pytest and the native CLI, a clean wheel build from an sdist, imports outside the repository and release packaging for Company AI and the full identity/BFF service. By default, `report.json`, stage logs and outputs are retained in a private temporary directory. Select a report directory with `--output NEW_DIRECTORY`. CI runs the same command and retains the evidence. Add `--with-archive` or `--archive-dir` to verify the archived bytes against SHA-256. The default report explicitly records this check as skipped.

Rate-limit tests start a temporary Redis process listening only on a private Unix socket and stop it afterwards. The system Redis service stays independent, and usage and PostgreSQL tests do not access production billing data.

## Distribution of services and operational tools

`examples.deployment.registry` serves the `/deployment-registry` HTTP path with the established setting names, tables and signing contract. The former parallel registry directories have been consolidated, with no adapter for the old namespace. From this deployment package, the Python wheel and identity/BFF bundle include `registry/` and the parent package entry points. Other deployment, diagnostic, development and archive utilities must be run explicitly from the workspace.

The one-off scripts for the A/B LAN migration completed on 26 October 2026 have been removed. The [LAN migration record](../../docs/lan-nginx-transport-2026-10-26.md) documents verification and backup locations.

Ongoing Nginx/systemd configuration and repair tools remain. Host-specific scripts for initial TLS activation and removal of the old port 8443 listener have been retired. For new deployments, prepare certificates for the target host, install the vhost and validate the syntax. The current vhost, old-URL redirect template and renewal reload hook remain available without modifying existing installations.

A standalone company MCP process handles the public routes. WebUI hosts the private resource authority and the user's confirmation page. The [Nginx template](nginx/company-mcp.conf.example) forwards public routes and blocks private endpoints. The MCP process does not hold database or vault credentials or the IdP client secret. Deployment and health checks are covered in the [company MCP design](../../docs/company-ai-codex-design.md).
