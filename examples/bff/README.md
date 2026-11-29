# Web Backend-for-Frontend

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

Installation, testing and packaging follow the root [contributor guide](../../CONTRIBUTING.md).

The Web BFF is a separate code module mounted by
`examples.db_management.app` in the shared FastAPI process on port `8005`.
Nginx exposes it at `/bff/`. It owns the opaque Web session cookie, CSRF
checks, JWT refresh and the allowlisted HTTP proxy to backend services.

Run the shared process with:

```bash
uv run --frozen --no-dev --extra identity-services ai-gateway exec identity -- python -m uvicorn examples.db_management.app:app \
  --host 127.0.0.1 \
  --port 8005 \
  --workers 4 \
  --timeout-graceful-shutdown 10
```

Public routes:

- `GET /bff/auth/oidc/login?return_to=/...`
- `GET /bff/auth/oidc/callback` (Keycloak callback only)
- `GET /bff/auth/oidc/logout?state=...` (one-use global logout bridge)
- `GET /bff/auth/account` (Keycloak Account Console)
- `GET /bff/auth/session`
- `GET /bff/auth/csrf`
- `POST /bff/auth/logout`
- `/bff/{allowlisted-service}/*`

The main application's OIDC sign-in entry point, `https://<app-host>/login`, redirects to `/bff/auth/oidc/login`. Keycloak handles passwords, hCaptcha and MFA when configured.

The canonical service names are `chat`, `db_management`, `detection`, `fcm`,
`files`, `streaming`, `streaming_web`, and `violations`. For example, sites are
listed through `GET /bff/db_management/list_sites`.

For violation list and detail responses, the BFF rewrites `image_url` and
`thumbnail_url` to `/bff/violations/...`. This keeps evidence requests on the
same cookie-authenticated route instead of exposing the violation service's
internal root paths to the browser.

Unsafe requests require an allowed `Origin` and `X-CSRF-Token`.

## Keycloak and OpenID Connect single sign-on

In the OIDC-only deployment, the web sign-in button opens the BFF entry point.

```text
GET /bff/auth/oidc/login?return_to=/violations
```

The BFF generates single-use `state` and an S256 PKCE verifier. It encrypts Keycloak access and refresh tokens in Redis. The browser receives an opaque HttpOnly session cookie. The callback verifies the access token's signature, issuer and `OIDC_AUDIENCE`, then maps the Keycloak `sub` to `user_identities(provider=keycloak)`. The local tenant, role, group, site and feature records govern authorisation.

The BFF requests an ordinary refresh token and omits `offline_access`. Refresh extends the same online SSO session used by Visionnaire and the Keycloak Account Console. Both request reauthentication after the SSO idle timeout or maximum lifetime.

To sign out, first send a CSRF-protected `POST /bff/auth/logout`. After clearing its UI state, Flutter Web navigates the top-level browser to the single-use, token-free `global_logout_url` from the response. The BFF clears its cookie and redirects the browser to Keycloak's RP-initiated logout using Keycloak's own HttpOnly SSO cookie. Keep OAuth tokens out of JavaScript, browser storage and the logout URL. The top-level navigation must use the supplied URL.

Use a dedicated Visionnaire `OIDC_AUDIENCE`, such as `visionnaire-api`. Give Open WebUI a separate OIDC client whose tokens exclude this audience. Google and Apple branded buttons can open `/bff/auth/oidc/login?return_to=/&idp_hint=google` or use `idp_hint=apple`. The BFF forwards the allowlisted provider hint to Keycloak. Keycloak handles the social tokens.

The account settings page links to `/bff/auth/account` to change a password. With `OIDC_PASSWORDS_MANAGED_EXTERNALLY=true`, the old password-change and reset APIs return `409 password_managed_by_identity_provider` and the Keycloak Account Console URL. The switch also disables the old password, Google, Apple and legacy refresh sign-in paths. Use `/bff/auth/oidc/login`. The Keycloak login theme displays hCaptcha and the Keycloak server-side provider verifies it. The web client does not submit another hCaptcha token.

## Push-device registration

After a successful BFF login, Flutter Web obtains the CSRF token from
`GET /bff/auth/csrf` and registers its Firebase device token through:

```text
PUT /bff/fcm/devices
X-CSRF-Token: <csrf-token>
```

The BFF injects the server-side bearer token. Browser code must not access or
send an access token itself. The JSON body must contain only `device_token`,
`device_lang`, and `platform` (`web`).

Live playback does not use a dedicated BFF playback service. Flutter Web uses
the generic, allow-listed `db_management` proxy, while Native clients call the
same façade through the public API root:

```text
Web:    POST   /bff/db_management/api/playback/sessions
Web:    POST   /bff/db_management/api/playback/walls
Web:    POST   /bff/db_management/api/playback/sessions/renew
Web:    DELETE /bff/db_management/api/playback/sessions/{id}

Native: POST   /hazard/api/db_management/api/playback/sessions
Native: POST   /hazard/api/db_management/api/playback/walls
Native: POST   /hazard/api/db_management/api/playback/sessions/renew
Native: DELETE /hazard/api/db_management/api/playback/sessions/{id}
```

Web clients keep renewal requests on the BFF path even if a Native-form
`renew_endpoint` appears in a response.

Keeping BFF code in this package preserves a clear security boundary without
adding another process, database pool or deployment unit.

## Source modules and deployment

`proxy.py` orchestrates allowlisted requests. `proxy_tokens.py` owns refresh and
session reconciliation; `proxy_http.py` and `proxy_streams.py` own HTTP/SSE
transport. `proxy_headers.py` and `proxy_responses.py` perform bounded header and
response conversion. `proxy_config.py` constructs immutable BFF options once per
application. HTTP clients use named lifespan profiles.

`python -m examples.bff.deployment STAGE` produces `identity-services.zip` and a
format-2 `bff-artifact.json`. The bundle contains the BFF and its auth, management,
registry and shared dependencies. Deploying only `proxy.py` is no longer supported.
The activation tool verifies every module and stages a complete source root under
its SHA256. A backed-up systemd drop-in switches the BFF to that release through
`python -B -m examples.bff.serve --config PRIVATE_CONFIG`; rollback restores the
previous configuration and entry point. The host checkout stays intact for other
services. Releases contain the single `identity/models/` registry and exclude the old
flat model module. Install the identity-services runtime dependencies before switching.

The identity bundle also includes `identity/settings/` and
`examples/identity/accounts/`. Provider verification, native proof
transactions, local accounts and Keycloak administration are constructed once
per application; their HTTP clients and JWKS caches stay within that application.
