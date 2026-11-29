# AI development site

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

Nginx on host A forwards `https://ai-dev.changdar-server.mooo.com` to `127.0.0.1:18082`. Open WebUI uses the development site's dedicated LiteLLM instance and database.

The company website's separate development BFF can access this service through `/bff/ai_access/api/company-ai`. `python3 examples/deployment/dev/connect_bff.py` configures only the two development installations' private settings on A and retains backups. After applying the configuration, restart `ai-gateway-dev-ai-access` and `construction-dev-management`. The `Construction-Hazard-Detection` repository manages the company development gateway and BFF. The BFF uses the fixed loopback port 18083 and the development audience. It holds neither the LiteLLM master key nor the company-ai bridge key. Windows and ai-dev keep their existing entry points.

## Environment isolation

| Component | Development configuration |
| --- | --- |
| Source checkout | A, `/home/changdar/Documents/ai-gateway` |
| Open WebUI | A, `127.0.0.1:18082` |
| LiteLLM | A, `127.0.0.1:14002` |
| PostgreSQL | Dedicated Compose container on A at `127.0.0.1:15432` |
| Databases and roles | `openwebui_dev` and `litellm_dev`, with no copies of production data |
| Files, jobs and uploads | `~/.local/share/ai-gateway-dev` |
| Private configuration and keys | `~/.config/ai-gateway-dev`, excluded from Git |
| OIDC | Shared Keycloak realm with a separate `open-webui-dev` client |
| Models | Existing cloud models and A's Gemma 4 and OCR. Gemma uses `127.0.0.1:5003`, sharing the loaded GPU model |

Currently only ChangDar has the development client's `dev-user` and `dev-admin` roles. Development users cannot modify production Keycloak accounts through the shared account management API. Grant new testers only this client's `dev-user` role.

On start-up, the development site adds any missing INFO notices for “帳號與連線” (accounts and connections), “EIP 公文工作台” (EIP document workbench) and “公司工作助理” (company work assistant), and preserves other announcements. The accounts notice explains that the development site does not offer shared Keycloak account administration.

Development LiteLLM allows eight concurrent model requests across the site. The chat and document keys share this capacity. The company assistant can run eight jobs across different users, the document model allows eight requests and OCR processes one request at a time. Each user's daily cloud allowance is US$1. The chat and document service keys each have a separate US$1 per day ceiling. These limits apply to development LiteLLM only. The OCR limit covers development jobs. Production shares the OCR service and GPU, so monitor the combined load during large tests.

EIP/NAS bindings and company assistant permissions are not copied. Manually binding a real external account in development connects to the real system. `company_agent` uses the development LiteLLM URL and normal user key. At start-up it creates its own `checkpoint.key` and `nas.key` only when no encrypted data exists. If a key is missing while encrypted data exists, start-up stops and requires recovery of the key.

## Initial start-up on A as a regular user

```bash
~/.local/share/ai-gateway-dev/venvs/open-webui-0.13.5/bin/python -m examples.deployment.dev.setup
```

First prepare Docker, uv and a dedicated Open WebUI environment for the development site. LiteLLM also has a dedicated development virtual environment. `setup.py` reads the native YAML, merges development policy, selects model environment settings and handles pinned-version Prisma compatibility and client generation. `examples/litellm/profiles/dev.yaml` contains native policy blocks only. Models come from the main YAML. Generated configuration and the Prisma client are written only to the development environment.

By default, WebUI uses `~/.local/share/ai-gateway-dev/venvs/open-webui-0.13.5/bin/python`. The host needs this repository's application dependencies and site customisation packages. Set `WEBUI_DEV_PYTHON` for another installation path. You can rerun setup while preserving development data and keys. Prisma schema synchronisation runs without `--accept-data-loss`. Initial OIDC configuration reads A's private Keycloak administrator settings. The administrator password is never written into development service settings.

Maintain service settings manually in the root `config.local.toml`. Setup combines these settings with separately generated development credentials and produces JSON snapshots and `postgres.env` under `~/.config/ai-gateway-dev`. The latter passes the existing credentials to the PostgreSQL container. It requires no manual editing or shell sourcing. Keep generated snapshots, database credentials and keys private and outside Git. Rerunning setup retains existing development credentials.

## Legacy HTTPS entry point on B

```bash
sudo python3 "$HOME/ai-gateway-dev-gateway/deploy.py"
```

This deployment script is copied from `gateway.py` and supports the older topology in which DNS and the router direct ports 80 and 443 to B. It first checks A's private development health endpoint, then adds a separate Nginx site and ai-dev certificate using B's existing ACME account. It checks Nginx syntax before each reload.

After reloading, it waits up to 45 seconds, repeatedly verifying the development certificate, gateway/application markers and health response with TLS validation enabled. B's existing certbot timer renews the certificate and a post-renewal hook reloads Nginx. On an existing deployment, run `python3 "$HOME/ai-gateway-dev-gateway/deploy.py" --verify-only` on B to recheck without sudo, reloading Nginx or requesting a certificate.

## Daily development on A

On 28 November 2026 the development site used Open WebUI `0.13.5` and LiteLLM `1.111.0`. Their environments are `~/.local/share/ai-gateway-dev/venvs/open-webui-0.13.5` and `~/.local/share/ai-gateway-dev/venvs/litellm-1.111.0`, respectively. See the [LiteLLM guide](../../litellm/README.md) for all version pins, production deployment and rollback.

```bash
systemctl --user restart ai-gateway-dev-litellm ai-gateway-dev-webui
systemctl --user status ai-gateway-dev-webui ai-gateway-dev-litellm ai-gateway-dev-relay
journalctl --user -u ai-gateway-dev-webui -n 80 --no-pager
~/.local/share/ai-gateway-dev/venvs/open-webui-0.13.5/bin/python -m examples.deployment.dev.verify
```

`verify.py` reads the expected model list and global concurrency policy from the generated LiteLLM YAML, checks service and database readiness and verifies the OIDC login redirect. Browser SSO and full protocol and budget acceptance require separate checks. The custom development role check must accept the current Open WebUI `token_claims` keyword argument. It accepts only `dev-user` and `dev-admin` in `dev_roles`. It uses the OAuth manager's verified token claims only if userinfo lacks the field.

```bash
python3 -m pytest examples/deployment/dev/test_isolation.py examples/deployment/dev/test_gateway.py examples/deployment/dev/test_state.py -q
~/.local/share/ai-gateway-dev/venvs/open-webui-0.13.5/bin/python -m examples.deployment.dev.test_oauth_callback
```

The callback tests run the installed WebUI login callback. They cover development administrators and ordinary users, fallback to ID token claims and denial of accounts without a development role. IdP responses, data writes and login credential issuance use test doubles. Verify actual Keycloak login in a browser. On 14 October 2026 the previous role check signature was fixed to handle `unexpected keyword argument 'token_claims'`, and 32 tests passed.

To verify the full company assistant flow, run `~/.local/share/ai-gateway-dev/venvs/open-webui-0.13.5/bin/python -m examples.deployment.dev.smoke_company`. It creates a labelled development test chat, calls a real model and checks that the job finishes and that the chat result is saved. This uses the development allowance.

### A-Xing, a local Gemma friend for irreverent banter

Select **阿醒｜戀愛腦嘴砲朋友** (`love_brain_friend`) in the model menu. The persona uses the existing Gemma 4 12B model to tease friends about romantic infatuation, challenge excuses about ambiguous relationships or simply trade jokes. Say “今天別嗆” to switch to a gentler tone. It offers four conversation starters, uses text-only local chat with no cloud charges and suppresses reasoning output to reply directly.

The persona specifies identity, contrasting personality traits, friendships, interests, speaking rhythm and ways to switch tone. Version three is a blunt, cheeky friend who can swear naturally, pick up slips of the tongue and respond to a challenge. Replies usually run to 15–80 Chinese characters and stop once the joke lands. It gives short advice when explicitly asked. It introduces itself as “阿醒”, identifies itself truthfully as AI when asked and names Gemma when asked a technical question. It invents no human biography. It can chat about everyday trivia, give just one sentence on request or provide just the message the user asks it to draft. Say “今天別嗆” to stop the teasing. After editing the persona, start a fresh conversation so old replies do not influence its tone.

See the [persona definition](personas/love_brain_friend.json) and [prompt](personas/love_brain_friend.prompt.txt). After editing, update A-Xing with `~/.local/share/ai-gateway-dev/venvs/open-webui-0.13.5/bin/python -m examples.deployment.dev.persona love_brain_friend`. Routine prompt changes do not require a restart. `setup.py` generates LiteLLM routes and environment snapshots. `persona.py` checks the existing zero-cost route and installs the persona without editing deployment configuration. `seed.py` also installs the persona when reconfiguring development.

For existing accounts verified as development operators, `persona.py` creates missing WebUI credential/session records. It generates a random password and does not store it as plain text. Disabled accounts stay disabled and the configured OIDC restrictions still apply. Verification uses a short-lived automation token carrying the current session stamp to honour WebUI login revocation.

```bash
~/.local/share/ai-gateway-dev/venvs/open-webui-0.13.5/bin/python -m examples.deployment.dev.smoke_friend --output docs/love-brain-friend-dev-v3-validation-2026-10-14.json
```

This check runs through the development WebUI, confirms the latest prompt is saved and exercises fourteen scenarios. These cover introductions, personality, true AI and model identity, teasing about infatuation, sharper banter, unequal effort, one-line repartee across turns, feedback about a customer-service tone, everyday conversation, avoiding overinterpretation, comforting someone, continuing to listen and drafting a message. Output includes synthetic dialogue and token usage. Automated checks cover some rules. Assess the humour and naturalness from the replies. The [first](../../../docs/love-brain-friend-dev-validation-2026-10-14.json) and [second](../../../docs/love-brain-friend-dev-v2-validation-2026-10-14.json) versions provide baselines for the [third-version results](../../../docs/love-brain-friend-dev-v3-validation-2026-10-14.json).

After editing Function source, run `~/.local/share/ai-gateway-dev/venvs/open-webui-0.13.5/bin/python -m examples.deployment.dev.seed` to update the Function stored in development. Then restart the development WebUI. The production Function is managed separately.

Run the full Gemini 4 Argon integration check with the following command.

```bash
~/.local/share/ai-gateway-dev/venvs/open-webui-0.13.5/bin/python -m examples.deployment.diagnostics.gemini4_smoke --output docs/gemini4-dev-validation-2026-10-14.json
```

This test covers the LiteLLM/WebUI model lists, chat, streaming, three reasoning levels, a tool round trip, JSON schema and recording the cost in the database. It uses the development allowance. The systemd `Requires` dependency may also stop WebUI when development LiteLLM restarts. Once LiteLLM is healthy, run `systemctl --user start ai-gateway-dev-webui ai-gateway-dev-relay` to restore access.

Git commits and pushes save source code. Validate changes in development and deploy them to production separately. Never synchronise development databases or private settings into production. All development user units are enabled. Keep user lingering enabled on A. When A is shut down, the development site and the shared OCR service are unavailable.

### Self-service Windows setup for Claude Code

The separate `ai-gateway-dev-ai-access` service listens on `127.0.0.1:18083` on A. It handles device binding, restricted virtual keys, automatic renewal and revocation through the existing ai-dev entry point. WebUI holds the loopback bridge credential. The management service retains the LiteLLM master key. For initial configuration use `examples/deployment/dev/setup_ai_access.py`. See the [backend and deployment guide](../../company_ai_access/README.md).

Flutter is developed in a separate repository on another computer. Provide the [Flutter integration guide](../../../docs/company-ai-access-flutter-handoff.md) and [OpenAPI contract](../../../docs/company-ai-access-openapi.json) to the Flutter engineer. The default approval page is `/company-ai/setup`, with `/company-ai/portal/` reserved for the Flutter build. The feature retains the existing Keycloak subject budget mechanism. The CLI and WebUI share the development US$1 per day allowance. Production runs a separate Company AI Access service with its own device registry.

After enabling the service, include `ai-gateway-dev-ai-access` in routine checks and in the service list when stopping development. Keep its private settings and registry separate from production. Follow the handover guide on Windows to test actual DPAPI storage, browser approval and Claude Code launch.

Stop the development services while retaining data.

```bash
systemctl --user stop ai-gateway-dev-relay ai-gateway-dev-webui ai-gateway-dev-litellm ai-gateway-dev-db
```
