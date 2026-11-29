# Identity core

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

This package owns accounts, authentication, authorisation, tokens and sessions. The management application `examples.db_management.app:create_app` mounts its routers. The browser adapter lives in `examples.bff`. The old `examples.auth` and management-owned authentication namespaces have been removed. Existing HTTP paths, schemas, cookies, claims, environment variables and database tables retain their names. See the [contributor guide](../../CONTRIBUTING.md) for installation, testing and packaging.

| Location | Responsibility |
| --- | --- |
| `accounts/` | Account management and linking, passwords, recovery, email verification and consent |
| `sessions/` | Sign-in, JWT issuance and verification, atomic refresh and revocation, browser session storage and cleanup |
| `providers/` | OIDC/Keycloak verification, social identities and native sign-in transactions |
| `authorization/` | Groups, feature permissions and default site entitlements |
| `routers/`, `schemas/` | Public HTTP routes and data contracts |
| `settings/`, `config.py` | A typed configuration snapshot for each application |
| `runtime.py`, `lifespan.py` | Application-owned authentication dependencies and their lifecycles |
| `models/`, `database.py` | The single SQLAlchemy metadata registry, shared business models and database connections |
| `redis_pool.py`, `redis_counters.py`, `cache.py` | Shared Redis connections, atomic rate limiting and the account cache |
| `adapters/` | Host integrations, including on-demand resolution of the current WebUI user by `webui.verified_user` |

The application lifespan manages SQLAlchemy and Redis. Using the existing model registry avoids a second Base or a migration for the package move. The management host owns playback and site media cleanup. BFF and management code stay outside the identity core.

`providers/subjects.py` exposes the pure `linked_subject` operation for an already trusted provider link. It preserves the linked subject. JWT and OIDC/Keycloak verification belong to the providers. Core modules run without importing host code. The WebUI adapter in `adapters/webui.py` loads the host only when it resolves the user. The host retains its Filter/Valves and request-body identity checks. Usage services receive the verified subject. This separation preserves the sign-in, session and HTTP contracts.

## Token boundaries

- Local password sign-in uses single-use PostgreSQL tokens for recovery and email verification. Redis manages sessions and detects reuse of rotated refresh tokens.
- In OIDC mode, the configured Keycloak/OIDC provider is the identity authority. This package verifies and links identities.
- BFF sessions use the shared store. The browser adapter handles cookies, CSRF, redirects and proxy refresh.
- `examples.company_ai_access` manages company AI device credentials independently of the user's refresh-token family.

## Maintenance and testing

For changes to sign-in, recovery, refresh or identity contracts, check the neighbouring backend and Flutter client. The Keycloak-only backend retains its own identity authority. Follow the [cross-repository authentication contract](../../docs/authentication-cross-repo.md), the contributor guide's [offline validation procedure](../../CONTRIBUTING.md#離線驗證) and the [service index](../README.md) for environment settings and start-up.
