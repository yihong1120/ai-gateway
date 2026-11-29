# Reclassifying historical AI usage

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

`reclassify.py` has three stages, `prepare`, `apply` and `rollback`. Run it in the private production environment on host B using the WebUI Python installation with psycopg and the LangGraph encrypted serialiser. It changes only `LiteLLM_SpendLogs.metadata`. The `end_user`, amount, tokens, model and timestamp are preserved. It neither creates OIDC links nor assigns documents to a user in the absence of evidence.

## Evidence and classification

- `company_agent` requires an exact match between `AIMessage.response_metadata.id` in the encrypted checkpoint and the billing `request_id`. The checkpoint's `billing_identity.owner` must match the server-side `jobs` owner and the `web_jobs` owner if present. The subject must be linked to an account in the current tenant and match the entry's existing `end_user`. Conflicts are reported and skipped.
- `official_document` requires the dedicated document key pinned in the configuration. A nearby timestamp or similar filename is insufficient.
- Unattributed entries are reclassified using `call_type`, the dedicated document key, the existing identity and `status`. Records with an identity from another tenant are excluded from reassignment.

`prepare` reads entries completed at least five minutes ago. It saves a private plan, the original metadata, evidence and a hash of each entry's billing fields. Keep the directory outside Git with mode `0700` and files at `0600`. The ordinary report contains aggregate figures only. The plan is tied to its host, database and file hashes. `apply` locks the target rows in one transaction and rolls back the entire batch if billing fields or metadata have changed. It checks every entry again before committing.

## Running the tool

Run the following from the repository root. Set `--root` to the production checkout containing the private `config.local.toml`. The tool reads `[ai_usage]`, `[litellm]` and `[webui]` separately to preserve each process's identity and keys. `AI_USAGE_ADMIN_DATABASE_URL` under `[ai_usage]` explicitly selects the account directory, which is queried in a read-only transaction. The tool does not depend on private snapshots from other repositories or old migration directories. WebUI and LiteLLM settings come from the same configuration read. Keep write receipts as private operational evidence. Verify the sources, tests and dry-run totals before applying the plan.

```bash
ai-gateway exec ai_usage -- python -m examples.ai_usage.deployment.reclassify prepare \
  --run-dir /private/usage-reclassification-UNIQUE

ai-gateway exec ai_usage -- python -m examples.ai_usage.deployment.reclassify apply \
  --run-dir /private/usage-reclassification-UNIQUE
```

For recovery, replace `apply` with `rollback` and use the same run directory. A rollback requires a successful apply and metadata that still matches the corrected version for every record. Later edits prevent overwrites. Each action writes a receipt on completion. A plan cannot be applied twice. Roll back API code and metadata separately. Version 1.4.0 can still read the corrected `company_agent` source label.

The report's 30-day comparison window was 29 September to 28 October 2026 in Asia/Taipei. The actual `prepare` scan covers all retained, completed records.

## Native app and browser usage routes

The usage routing tool moved from `deploy/ai_usage_mobile_route/deploy.py` in the construction safety repository to `examples/ai_usage/deployment/mobile_route.py` here. The target host, Nginx configuration file and backup directory stay the same. Moving the source does not deploy or modify the live configuration.

This tool performs a one-off change to the cookie-only BFF route in `phase6-main.conf`. Native app Bearer requests go to AI Usage at `127.0.0.1:8012`. Browser requests go through the BFF at `127.0.0.1:8006`, which validates the session cookie. The public path and Bearer and cookie forwarding contracts stay the same. Each backend validates its own credential.

From the root of the checkout on the target host, run the check explicitly.

```bash
python -m examples.ai_usage.deployment.mobile_route --check
```

To apply the change, run the command without `--check` on the target host with appropriate privileges.

```bash
sudo python3 -m examples.ai_usage.deployment.mobile_route
```

The tool backs up the site's configuration, writes the Nginx map and location, runs `nginx -t`, reloads Nginx and verifies both authentication routes and all three sites. If applying the change or probing the routes fails, it restores the site configuration, removes the new map, checks the configuration again and reloads. Models, AI billing, the database and user permissions are outside the changes it makes.
