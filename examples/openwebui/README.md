# Open WebUI integration

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

For installation, testing and release procedures, see the [contributor guide](../../CONTRIBUTING.md).

This directory contains the WebUI application assembly, launcher and Function entry points. Install upstream WebUI in a separate environment. The Function sources formerly under the root `openwebui/functions/` directory moved here.

| Location | Responsibility |
| --- | --- |
| `functions/company_agent_pipe.py` | Company assistant entry point, delegates to `company_agent` |
| `functions/official_document_processor_pipe.py` | Official document entry point, delegates to `examples.official_document_workflow` |
| `functions/my_daily_usage_pipe.py` | The signed-in user's usage and budget for today |
| `functions/keycloak_subject_budget_filter.py` | Gets the Keycloak subject from a trusted login identity and supplies it to LiteLLM for billing |
| `app.py`, `serve.py` | Assemble product routes and resource lifecycles, and start WebUI |
| `smoke.py` | Opt-in check of the WebUI model list, signed-in streaming and optional billing reconciliation |

WebUI loads each Function from its source. Importing `examples.openwebui.functions` alone does not load the files, connect to a service, install Functions or deploy anything. Each Function retains its ID, configuration and behaviour. Each product package owns its core workflow.

`examples.openwebui` and `examples.openwebui.functions` ship with the Python package. The company assistant deployment tool uses `importlib.resources` to read the installed Function source without relying on the repository root. Other repository tools use `examples/openwebui/functions/`. The old host B upgrade and probe scripts have been removed. [Historical Open WebUI upgrade record](../../docs/openwebui-upgrade-0.12.4-2026-10-27.md)

See the [official document guide](../../docs/openwebui-official-document-processor.md) for document processing.

## Identity and personal usage

The Filter retains its Valves and protects `body.user` against forgery. It uses the identity supplied by the trusted host. `examples.identity.adapters.webui.verified_user` calls the host resolver lazily to obtain a verified user. `examples.identity.providers.subjects.linked_subject` resolves a stable subject only from trusted provider links. The existing identity authority verifies JWTs, OIDC and Keycloak identities.

`my_daily_usage_pipe.py` uses `__request__.app.state.daily_usage` only at the WebUI boundary. It passes the user's subject to the usage core and renders the result with the shared presentation code. The app factory captures a settings snapshot. The app lifespan creates and closes the shared HTTP client. The query uses the LiteLLM reader directly, without a per-request fallback client or a call to the public AI Usage HTTP API.

`[webui]` uses `LITELLM_USAGE_READER_KEY`, `LITELLM_USAGE_BASE_URL`, `LITELLM_DAILY_BUDGET_USD` and optionally `AI_USAGE_LOCAL_MODEL_NAMES`. It requires neither the complete `[ai_usage]` section nor that API's OIDC settings or the gateway master key. The reader key must be able to read all spend logs for the user. Incomplete records result in a pending-verification message and no estimate of the remaining budget. [Usage service](../ai_usage/README.md#personal-usage-in-webui)

## Signing in with Visionnaire SSO

The production site offers only Visionnaire SSO. Set `ENABLE_LOGIN_FORM = "false"` and `OAUTH_AUTO_REDIRECT = "true"` in `[webui]`. After restart, the login page redirects the browser straight to Keycloak. A valid Keycloak session returns the user to WebUI. Otherwise Keycloak prompts for login. Operators can open `/auth?form=true` to select SSO manually. Check the public `/api/config` for `oauth.auto_redirect` set to `true` and `oidc` as the sole entry in `oauth.providers`.

## Starting WebUI

The production host was verified with `open-webui==0.13.5` on 26 November 2026. When rebuilding, install this exact version into a separate host environment and use the custom launcher below with the site's verified overlay. [Open WebUI v0.13.5](https://github.com/open-webui/open-webui/releases/tag/v0.13.5)

In a Python environment with the WebUI host and this repository's application dependencies installed, use the existing private environment, `WEBUI_SECRET_KEY` and `DATA_DIR`.

```bash
ai-gateway exec webui -- python -m examples.openwebui.serve
```

The ASGI factory is `examples.openwebui.app:create_app`. It installs each product's routes, scheduling and resource lifecycle once. `examples.shared.runtime` supplies shared facilities. WebUI owns the launcher and app adapter formerly held by the document package. Update systemd's start command when upgrading an existing environment. The unit template uses the command above directly, with no EIP launch command override. A template change does not modify or restart a running service. [systemd unit template](../deployment/systemd/openwebui.service.example)

Existing installations must install the updated application package into the WebUI host's Python environment with `uv pip install --python /path/to/webui/bin/python /path/to/dist/ai_gateway-0.1.0-py3-none-any.whl`, update the saved Function source and use the canonical app factory to obtain the app-owned usage service. Keep the existing Function IDs and filenames. Updating source alone does not install, deploy or restart the service.

## Manual smoke test

Run in a local Python environment with the Open WebUI host and this repository's application dependencies installed.

```bash
python -m examples.openwebui.smoke --help
python -m examples.openwebui.smoke --base-url http://127.0.0.1:8080 --output /private/webui-smoke.json
```

`--help` lists the arguments. A real test requires a running WebUI and an existing operator in the selected WebUI database. Link the account to an OIDC subject and grant it access to and quota for `gemini-3.5-flash-lite`. The tool uses the current session stamp to issue a three-minute automation token, checks health and the authenticated model list, then sends one real chat request and checks the stream ends cleanly. This consumes quota and runs separately from ordinary offline tests. Reports and standard output omit tokens and other credentials. Write `--output` to a private directory.

By default, settings come from `[webui]` in the central `config.local.toml`. `AI_GATEWAY_CONFIG` can select a central file. `--web-config /private/config.toml` selects a file of the same format or an existing WebUI JSON deployment snapshot. The shared configuration module reads both. `--base-url` is the WebUI origin to check. It requires no separate WebUI environment file.

To verify the request's LiteLLM attribution and cost, append `--llm-config config.local.toml`. This optional check reads `[litellm]` from the central file or accepts an existing LiteLLM JSON snapshot. It matches the response's request ID to the spend record, operator subject and actual cost. Without it, the test checks only the WebUI path. Both checks read their own section of the shared configuration.

## Resource backend for the stand-alone company MCP service

The separate `company_mcp.serve` process exposes the public MCP. WebUI hosts the user's bindings, confirmation pages and the private `POST /internal/company-mcp` authority. For each request, it verifies the loopback source, dedicated service key and the user's resource OAuth assertion, derives the owner and enforces the original ACL. Explicitly block this endpoint in Nginx and exclude it from BFF and public forwarding allowlists. Public `/company-mcp` is served only by the MCP process.

`[webui]` retains the IdP introspection secret and existing data and encryption keys, with a dedicated `COMPANY_MCP_BACKEND_KEY`. The operating system user running the stand-alone MCP service must only be able to read its own `[company_mcp]` settings file. Start and stop the processes independently. Restarting MCP neither restarts WebUI or its document workers nor reanalyses saved documents. [Company MCP design and operation](../../docs/company-ai-codex-design.md)
