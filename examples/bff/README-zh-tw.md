# 瀏覽器後端（BFF）

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

安裝、測試與發布方式見根目錄的[開發指南](../../CONTRIBUTING.md)。

BFF 是獨立的程式碼模組，由 `examples.db_management.app` 掛載，與管理應用程式共用監聽連接埠 `8005` 的 FastAPI 程序。Nginx 透過 `/bff/` 對外提供服務。BFF 管理瀏覽器的工作階段 Cookie、檢查 CSRF 權杖、更新 JWT，並透過 HTTP 將請求轉送至允許的後端服務。瀏覽器收到的 Cookie 只含工作階段識別碼。

使用以下指令啟動共用程序。

```bash
uv run --frozen --no-dev --extra identity-services ai-gateway exec identity -- python -m uvicorn examples.db_management.app:app \
  --host 127.0.0.1 \
  --port 8005 \
  --workers 4 \
  --timeout-graceful-shutdown 10
```

BFF 對外提供以下路徑。

- `GET /bff/auth/session`
- `GET /bff/auth/csrf`
- `POST /bff/auth/logout`
- `GET /bff/auth/oidc/logout?state=...`（僅供登出後立即在瀏覽器頂層開啟，一次有效）
- `GET /bff/auth/oidc/login?return_to=/...`
- `GET /bff/auth/oidc/callback`（僅供 Keycloak 完成登入後回呼）
- `GET /bff/auth/account`（開啟 Keycloak 帳號管理主控台）
- `/bff/{allowlisted-service}/*`

主應用程式的 OIDC 登入網址為 `https://<app-host>/login`，會將使用者重新導向 `/bff/auth/oidc/login`。Keycloak 負責帳號密碼驗證，並依設定執行 hCaptcha 與多因素驗證（MFA）。

可代理的服務名稱為 `chat`、`db_management`、`detection`、`fcm`、`files`、`streaming`、`streaming_web` 與 `violations`。例如，使用 `GET /bff/db_management/list_sites` 可列出站點。

BFF 會將違規清單與詳細資料中的 `image_url`、`thumbnail_url` 改寫為 `/bff/violations/...`。瀏覽器透過同源路徑與工作階段 Cookie 取得證據圖片，違規服務的根路徑僅供內部使用。

所有會變更狀態的請求都必須帶上允許的 `Origin` 與有效的 `X-CSRF-Token`。

## Keycloak 與 OpenID Connect 單一登入

本部署僅啟用 OIDC 登入。網頁版的登入按鈕應導向 BFF 登入端點，並以 `return_to` 指定登入後返回的路徑。

```text
GET /bff/auth/oidc/login?return_to=/violations
```

BFF 會產生一次性的 `state` 與 S256 PKCE 驗證碼，將 Keycloak 存取權杖與更新權杖加密存入 Redis。瀏覽器只會收到設有 HttpOnly 屬性的工作階段 Cookie。收到回呼後，BFF 先驗證存取權杖的簽章、簽發者及目標對象（`OIDC_AUDIENCE`），再用 Keycloak 的 `sub` 對應本機的 `user_identities(provider=keycloak)`。系統仍以本機的租戶、角色、群組、站點與功能權限紀錄決定使用者能執行哪些操作。

BFF 只請求一般更新權杖，會略過 `offline_access` 權限範圍。每次更新都會延長同一個 Keycloak 線上單一登入（SSO）工作階段。在同一個瀏覽器裡，使用者登入 Visionnaire 後可直接開啟 Keycloak 帳號管理主控台。當閒置時間或工作階段總長達到上限時，兩者都會要求重新驗證。

網頁版登出時，先以受 CSRF 保護的 `POST /bff/auth/logout` 發出請求。若使用 OIDC 工作階段，回應會包含一次有效且不含權杖的 `global_logout_url`。Flutter Web 清除介面上的登入狀態後，必須在瀏覽器頂層開啟這個網址。BFF 會清除自己的 Cookie，再將瀏覽器導向 Keycloak，透過 Keycloak 的 HttpOnly SSO Cookie 完成由應用程式發起的登出（RP-Initiated Logout）並結束該工作階段。請直接使用回傳的網址，避免自行組合 Keycloak 登出網址或用背景請求跟隨重新導向。OAuth 權杖須留在伺服器端，不得讓 JavaScript 讀取，也不得放入瀏覽器儲存空間或登出網址。

將 `OIDC_AUDIENCE` 設為 Visionnaire 在 Keycloak 中專用的權杖目標對象，例如 `visionnaire-api`。Open WebUI 與 Visionnaire 必須各自註冊 OIDC 用戶端，Open WebUI 的權杖不得包含這個目標對象，以免該權杖可用來呼叫 Visionnaire API。

若網頁要保留 Google 或 Apple 的品牌登入按鈕，Google 按鈕應導向 `/bff/auth/oidc/login?return_to=/&idp_hint=google`，Apple 按鈕則在同一路徑使用 `idp_hint=apple`。BFF 只會將允許的身分提供者提示轉送給 Keycloak。第三方登入權杖由 Keycloak 接收與驗證，BFF 不接收、驗證或儲存這些權杖。

帳號改由 Keycloak 管理後，請將帳號設定中的「變更密碼」連到 `/bff/auth/account`。設為 `OIDC_PASSWORDS_MANAGED_EXTERNALLY=true` 後，舊版 Visionnaire 密碼變更與重設 API 會回傳 `409 password_managed_by_identity_provider` 及 Keycloak 帳號管理主控台的網址，不再寫入本機 `password_hash`。這項設定也會停用舊版帳號密碼登入、Google 與 Apple 登入，以及舊版權杖更新路徑。登入按鈕必須使用 `/bff/auth/oidc/login`。hCaptcha 只顯示在 Keycloak 的登入頁面，由 Keycloak 伺服器端的提供者元件驗證。網頁用戶端不得再次嵌入 hCaptcha 或傳送其權杖。

## 推播裝置註冊

Flutter Web 透過 BFF 登入後，先呼叫 `GET /bff/auth/csrf` 取得 CSRF 權杖，再透過以下端點註冊 Firebase 裝置權杖。

```text
PUT /bff/fcm/devices
X-CSRF-Token: <csrf-token>
```

BFF 會在伺服器端加上 Bearer 權杖。瀏覽器程式不得讀取或自行傳送存取權杖。JSON 請求本文只能包含 `device_token`、`device_lang` 與 `platform`，其中 `platform` 的值為 `web`。

直播播放沿用既有的 `db_management` 服務。Flutter Web 經由 BFF 代理，原生用戶端則從公開 API 的根路徑呼叫相同的播放介面。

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

即使回應中的 `renew_endpoint` 採用原生用戶端的路徑格式，網頁版仍須透過 BFF 路徑延長播放工作階段。

BFF 的存取控制集中在獨立套件中，部署時與管理應用程式共用程序、資料庫連線池及部署單元。

## 原始碼與部署

`proxy.py` 協調允許轉送的請求。`proxy_tokens.py` 負責更新權杖與核對工作階段，`proxy_http.py` 與 `proxy_streams.py` 處理 HTTP 與 SSE 傳輸。`proxy_headers.py` 與 `proxy_responses.py` 依轉送規則轉換標頭及回應。`proxy_config.py` 在各應用程式中建立一次 BFF 設定，建立後即固定。應用程式負責管理各組具名設定所對應的 HTTP 用戶端，並在關閉時釋放資源。

執行 `python -m examples.bff.deployment STAGE` 會產生 `identity-services.zip` 及採用第 2 版格式的 `bff-artifact.json`。套件包含 BFF、身分驗證、管理、部署註冊及共用模組，部署時必須使用完整套件。啟用工具會逐一驗證模組，將完整原始碼放入以 SHA-256 命名的目錄，再備份並更新 systemd 設定覆寫檔，讓 BFF 以 `python -B -m examples.bff.serve --config PRIVATE_CONFIG` 啟動。回復版本時，工具會還原原先的設定與啟動指令，其他服務可繼續使用原本的工作目錄。切換版本前應先安裝 `identity-services` 的執行期相依套件。

發布套件使用 `identity/models/` 作為唯一的模型註冊入口，亦包含 `identity/settings/` 與 `examples/identity/accounts/`。各應用程式會各自建立身分提供者驗證、原生用戶端驗證交易、本機帳號及 Keycloak 管理所需的元件，並各自管理其 HTTP 用戶端與 JWKS 快取。
