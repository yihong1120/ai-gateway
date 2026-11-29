# AI Usage API

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

This read-only FastAPI service provides personal usage and optional administrative queries. Usage comes from LiteLLM spend logs. Administrative queries use a read-only account to obtain tenant, group and account mappings from the local directory. The service does not read LiteLLM, Open WebUI or Keycloak tables directly.

```text
Browser → Nginx /hazard/api/ai_usage/ → BFF → AI Usage :8012 → LiteLLM :4000
```

## Starting and connecting the service

Install the service environment as described in the [contributor guide](../../CONTRIBUTING.md), then prepare the service configuration.

```bash
cp -n config.example.toml config.local.toml
chmod 600 config.local.toml
uv run --frozen --no-dev --extra ai-usage ai-gateway exec ai_usage -- python -m uvicorn examples.ai_usage.app:app --host 127.0.0.1 --port 8012
```

The application reads `[ai_usage]` from the central configuration. Separate environment files are no longer loaded automatically. [Public configuration template](../../config.example.toml) · [systemd unit template](../deployment/systemd/ai-gateway-ai-usage.service.example)

- `LITELLM_USAGE_READER_KEY` is a dedicated key restricted to `/spend/logs/v2`. Keep the master key out of this service.
- Set `AI_USAGE_DAILY_BUDGET_USD` to the actual daily user budget in LiteLLM.
- The issuer, JWKS and audience must match the access token forwarded by the BFF. An IdP client secret is unnecessary.
- `AI_USAGE_LOCAL_MODEL_NAMES` classifies local models. Costs use the original `spend`.

The BFF allowlists `ai_usage` and forwards it to `BFF_AI_USAGE_API_URL`. Browser clients call `/hazard/api/ai_usage/...` using the BFF cookie and store neither a Bearer token nor the reader key. The API validates the JWT forwarded by the BFF, and its loopback listener is private. Existing sites serving both native Bearer and browser BFF requests can use the route check and apply tool. [Nginx configuration](../deployment/nginx/hazard-ai-usage.conf) · [Route tool](deployment/mobile_route.py) · [Deployment instructions and constraints](deployment/README.md)

## Personal usage in WebUI

The WebUI Pipe and this service share `UsageQuerySettings` and `LiteLLMUsageClient.daily_usage(subject)`, including complete reads, owner checks and aggregation rules. `presentation.render_daily_usage` renders the Markdown. The core takes only the subject. The WebUI adapter holds the request.

`adapters/webui.py` captures settings in the app factory. The app lifespan manages the shared httpx client. There is no process-global reader, per-request fallback client or HTTP call through the public usage API. Configure the restricted reader in WebUI's own section.

```toml
[webui]
LITELLM_USAGE_READER_KEY = "REPLACE_WITH_RESTRICTED_USAGE_READER_KEY"
LITELLM_USAGE_BASE_URL = "http://127.0.0.1:4000"
LITELLM_DAILY_BUDGET_USD = "4.00"
# AI_USAGE_LOCAL_MODEL_NAMES = "local-model"
```

These names follow the existing WebUI environment. The displayed budget should match the actual LiteLLM budget. WebUI uses neither a master key nor the full API and OIDC settings from `[ai_usage]`. It displays a pending-verification message if pages or records are incomplete, and withholds the balance. Costs use the spend recorded by LiteLLM. Pricing policy lives in `examples/litellm/config.yaml`.

To upgrade, install the updated repository application in the host Python environment with `uv pip install --python /path/to/webui/bin/python /path/to/dist/ai_gateway-0.1.0-py3-none-any.whl`, update the Function source and use the canonical WebUI app factory. The Function ID and filename are unchanged. Updating source files alone does not deploy or restart the host. [WebUI startup](../openwebui/README.md#starting-webui)

## Personal usage

`GET /v1/me/usage/daily?record_limit=50`

The verified token's immutable `sub` identifies the caller. Clients cannot select another user, email or `end_user`. The query selects today's spend in local time and restricts LiteLLM records by `end_user`. The response contains the period, budget, total spend, model statistics and recent records. It excludes prompts, completions, keys, raw metadata and the OIDC subject. `record_limit` limits the detail list. Budget and totals use the full day's data.

## Administrative usage

`GET /v1/admin/usage/{capabilities,groups,summary,users,records,unattributed-records}`

Set `AI_USAGE_ADMIN_DATABASE_URL` to the existing PostgreSQL account database and `AI_USAGE_OIDC_IDENTITY_PROVIDER` to the matching provider. A dedicated read-only account can use the existing tables without a migration.

```sql
GRANT SELECT (id, username, role, tenant_id, group_id, status) ON users TO usage_reader;
GRANT SELECT (user_id, provider, provider_user_id) ON user_identities TO usage_reader;
GRANT SELECT (user_id, family_name, middle_name, given_name) ON user_profiles TO usage_reader;
GRANT SELECT (id, name) ON group_info TO usage_reader;
GRANT SELECT (id, status) ON tenants TO usage_reader;
```

If PostgreSQL only permits the read-only directory account to connect over a Unix socket, include its directory and port as query parameters in `AI_USAGE_ADMIN_DATABASE_URL`. For example, use `postgresql+asyncpg://usage_reader:PASSWORD@/visionnaire?host=/var/run/postgresql&port=5432`. After deployment, sign in as an administrator, check `/v1/admin/usage/capabilities` and open one user's usage details. The personal API has its own LiteLLM connection.

The caller and tenant must be active. The API rereads the role and group on every request and links an account only by verified provider and subject. Name and email alone cannot establish a match. The super administrator follows the case-insensitive `ChangDar` username and administrator-role rules and can query their own tenant. An ordinary administrator can query only their own group. A user outside scope returns 404. An ordinary administrator requesting another group receives 403. If the administrative database is unconfigured, the response is `503 ai_usage_admin_not_configured` and the personal API remains available.

- Supply `start_date` and `end_date` together. Both dates are inclusive. Future dates are rejected. Omitting the dates selects today. `AI_USAGE_MAX_RANGE_DAYS` defaults to 366 and has a maximum of 366.
- The period's `reset_at` is midnight after the end date. The daily budget is returned only for a query covering precisely today.
- Group membership is current and includes disabled accounts that have not been deleted. Historical costs move with a user to their current group.
- Filter applications with `source`. `user_totals` and `service_totals` are reported separately. Official document service costs are excluded from personal budgets.
- Set `AI_USAGE_OFFICIAL_DOCUMENT_KEY_HASH` to the SHA-256 fingerprint of the dedicated document key. Existing metadata can attribute a record only when the fingerprint matches. Keep the raw key out of this setting and update the fingerprint at rotation.

Only a super administrator of the dedicated gateway tenant can see full billing, with no group or user filter. Set `AI_USAGE_GATEWAY_TENANT_ID` from the actual deployment. Do not assign an arbitrary shared gateway. Billing known to belong to another tenant is filtered even from unattributed results. In full mode, totals equal `attributed_totals` plus `unattributed_totals`. The front end uses `coverage` to distinguish full and attributed scope. Unattributed records do not infer names or groups. Categories include `document_service`, `identity_not_linked`, `system_operation`, `failed_request` and `missing_identity`. Failed requests retain their costs. Ordinary administrators and queries limited to a group or user cannot read unattributed details.

## Aggregation and completeness

Personal, administrative, source and model totals share one accumulator. Amounts are summed as Decimal and converted only on output. The summary avoids building detail-response objects for the whole batch. Detail endpoints build only the current page. Each administrative endpoint independently reads the gateway's billing for the selected period and filters it to visible identities, without a cache. The reader key needs access to all relevant logs. The API cannot detect entries hidden by the key itself.

Ranges larger than a single read are split into intervals. All intervals and pages share `AI_USAGE_MAX_LOG_PAGES`. A LiteLLM failure or invalid format returns `503 ai_usage_upstream_unavailable`. Incomplete reads return `503 ai_usage_data_incomplete`, preventing truncated data from understating spend or overstating remaining budget. Administrative success and error responses both carry `Cache-Control: no-store`.

## Maintenance and verification

Historical metadata reclassification requires verifiable evidence and preserves amounts, tokens and `end_user`. Historical deployment receipts in the root `docs/` directory record the versions used at the time. [Deployment and rollback](deployment/README.md) · [Personal usage client contract](../../docs/ai_usage_flutter_handoff.md) · [Administrative usage client contract](../../docs/ai_usage_admin_flutter_handoff.md)

```bash
python -m unittest tests.test_usage_aggregation tests.test_usage_attribution tests.test_ai_usage_service tests.test_ai_usage_api tests.test_ai_usage_admin tests.test_ai_usage_reclassify
```
