# 資料庫管理後端

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

安裝、測試與發布流程請參閱根目錄的[開發指南](../../CONTRIBUTING.md)。

這個 FastAPI 服務管理使用者、群組、功能權限、工地與串流設定。相鄰的 Construction-Hazard-Detection 專案透過 `main.py` 讀取已啟用的串流設定，執行即時偵測。

## 職責

- 驗證使用者以使用者名稱或電子郵件地址搭配密碼登入的請求，並支援更新 JWT。
- 讓原生應用程式以公司的一次性啟用碼換取部署識別碼，再於登入前透過公開登錄服務取得經 Ed25519 簽章的部署設定。
- 管理使用者、待審核的註冊申請、角色與群組。
- 依群組管理功能權限。
- 管理工地與各使用者的工地存取權限。
- 管理攝影機網址、串流名稱、模型識別碼、偵測選項、工作時段，以及是否即時發布串流等設定。

## 檔案

- `app.py` 是 FastAPI 應用程式的入口。
- `../identity/dependencies.py` 負責驗證 JWT、角色與工地存取權限。
- `routers/` 提供工地、串流、播放、部署與裝置註冊碼路由。應用程式也會掛載 `../identity/routers/` 的身分驗證、使用者、群組與功能路由。
- `schemas/` 定義 API 請求與回應使用的 Pydantic 資料模型。
- `services/` 透過 SQLAlchemy 以非同步方式存取資料庫。

## 執行

在專案根目錄執行以下指令。

```bash
uv run --frozen --no-dev --extra identity-services ai-gateway exec identity -- python -m uvicorn examples.db_management.app:app \
  --host 127.0.0.1 \
  --port 8005 \
  --workers 2 \
  --timeout-graceful-shutdown 10
```

啟動後可在 `http://127.0.0.1:8005/docs` 查閱 OpenAPI 文件。

## 必要設定

以公開的 `config.example.toml` 為範本，在專案根目錄建立私用設定檔 `config.local.toml`，將下列設定填入既有的 `[identity]` 區段。服務直接讀取這份設定，無須另建或載入 `.env`。

```toml
[identity]
DATABASE_URL = "postgresql+asyncpg://username:password@127.0.0.1/construction_hazard_detection"
DB_POOL_SIZE = "2"
DB_MAX_OVERFLOW = "1"
DB_POOL_TIMEOUT_SECONDS = "10"
DB_POOL_RECYCLE_SECONDS = "1800"
REDIS_HOST = "127.0.0.1"
REDIS_PORT = "6379"
REDIS_PASSWORD = "password"
JWT_SECRET_KEY = "replace-with-a-long-random-secret"
HCAPTCHA_ENABLED = "true"
HCAPTCHA_SECRET_KEY = "replace-with-your-hcaptcha-secret"
HCAPTCHA_SITE_KEY = "3e5cc8c8-0e36-4316-8416-63f0e4c635d0"
HCAPTCHA_BYPASS_KEY = "local-script-only-random-secret"
BFF_TOKEN_ENCRYPTION_KEY = "replace-with-an-independent-random-secret"
BFF_SESSION_COOKIE_NAME = "__Host-vn_session"
BFF_SESSION_COOKIE_SECURE = "true"
BFF_SESSION_TTL_SECONDS = "2592000"
MEDIA_SESSION_TTL_SECONDS = "600"
PLAYBACK_STREAMING_API_URL = "http://127.0.0.1:8800"
CORS_ALLOWED_ORIGINS = "https://changdar-server.mooo.com,https://visionnaire-cda17.web.app,http://localhost:3000,http://127.0.0.1:3000,http://localhost:5000,http://127.0.0.1:5000,http://localhost:8080,http://127.0.0.1:8080"
DEPLOYMENT_API_BASE_PATH = "/hazard/api"
DEPLOYMENT_REGISTRY_ED25519_PRIVATE_KEY = "load-from-secret-manager-only"
DEPLOYMENT_REGISTRY_KEY_ID = "registry-ed25519-2026-01"
DEPLOYMENT_REGISTRY_TTL_SECONDS = "86400"
BREVO_API_KEY = "replace-with-your-brevo-api-key"
MAIL_FROM = "verified-sender@example.com"
MAIL_FROM_NAME = "Visionnaire"
APP_PUBLIC_URL = "https://changdar-server.mooo.com"
PASSWORD_RESET_TOKEN_TTL_SECONDS = "1800"
```

所有 API 服務必須使用同一個 `JWT_SECRET_KEY`。`HCAPTCHA_SECRET_KEY` 與 `BREVO_API_KEY` 只可存於後端環境變數，切勿提交至 Git。`HCAPTCHA_BYPASS_KEY` 只供無法完成人機驗證的受信任後端指令稿使用，請勿提供給瀏覽器端程式。

後端使用 `BFF_TOKEN_ENCRYPTION_KEY` 加密保存的存取權杖與更新權杖。此金鑰不可提供給任何用戶端。Flutter Web 只會收到以不透明識別碼代表工作階段的 HttpOnly Cookie。原生應用程式則採用搭配 PKCE 的 OAuth 授權碼流程。

`CORS_ALLOWED_ORIGINS` 必須逐一列出允許傳送 Cookie 的網站來源。帶有憑證的請求不可使用萬用字元 `*`。

`DEPLOYMENT_REGISTRY_ED25519_PRIVATE_KEY` 須透過金鑰管理服務（KMS）、Secret Manager 或受保護的執行環境變數提供，並使用 Ed25519 PKCS#8 PEM 格式。私鑰不可寫入 Git、用戶端應用程式或 API 回應。`DEPLOYMENT_REGISTRY_TTL_SECONDS` 的有效範圍為 1 至 86400 秒。若缺少私鑰或私鑰無效，登錄服務會拒絕簽署部署設定。

使用 Docker Compose 時，請將 `PLAYBACK_STREAMING_API_URL` 設為 `http://streaming-web-backend:8000`。只有在所有服務都直接於主機上執行時，才使用 `http://127.0.0.1:8800`。

## 登入

`POST /login` 的帳號欄位可填入使用者名稱或電子郵件地址。

```json
{
  "identifier": "user@example.com",
  "password": "password",
  "hcaptcha_token": "frontend-hcaptcha-token"
}
```

`POST /auth/google` 與 `POST /auth/apple` 接受 Google 或 Apple 核發的登入權杖。若已綁定的本機帳號已啟用，後端回傳的 JWT 格式與帳密登入相同。新的第三方帳號會先建立為待審核使用者，經管理員核准後才能取得本機 JWT。

若權杖中的電子郵件地址已屬於現有帳號，後端會回傳 `account_link_required`。使用者須先用原有方式登入，再綁定第三方帳號。

已登入的使用者可透過下列 API 管理登入方式。

- `GET /auth/identities`
- `POST /auth/identities/google/link`
- `POST /auth/identities/apple/link`
- `DELETE /auth/identities/{identity_id}`

若帳號未設定密碼，且只剩下一個已綁定的第三方帳號，後端會回傳 `last_login_method` 並拒絕解除綁定，以保留最後一種登入方式。

### Keycloak 與 Open WebUI 共用登入

Visionnaire 透過本服務管理租戶、角色、群組、功能、工地及串流的授權資料。Keycloak 負責帳號、密碼、多因素驗證（MFA）、密碼重設及單一登入（SSO）。啟用 `OIDC_ENABLED=true` 後，BFF 可透過 `GET /bff/auth/oidc/login` 使用搭配 PKCE 的授權碼流程取得 Keycloak 權杖。串流、違規紀錄、FCM 等受保護的 API 都透過共用驗證層檢查權杖的適用對象（`OIDC_AUDIENCE`）。Open WebUI 連線至同一個 Keycloak 領域（realm），但須使用獨立的 OIDC 用戶端，其權杖不得包含 `visionnaire-api` 這個適用對象。

每個 Keycloak `sub` 都必須先在 `user_identities` 綁定一個本機使用者。可使用相鄰 Construction-Hazard-Detection 專案的 `scripts/keycloak_link_users.py` 預覽綁定關係，確認後再套用。此步驟無須讀取或搬移密碼雜湊值。設定範例、切換順序及密碼變更行為請參閱[身分驗證服務說明](../identity/README-zh-tw.md)。

完成切換後，請設定 `OIDC_PASSWORDS_MANAGED_EXTERNALLY=true`。此時 `/password/forgot`、`/password/reset`、`/update_my_password` 與兩個管理員密碼變更 API 都會停止寫入本機資料庫，並回傳 Keycloak 帳號管理介面（Account Console）的網址。Visionnaire 的帳號設定畫面應連到 `/bff/auth/account`，方便使用者從主應用程式進入 Keycloak 修改密碼。啟用此設定後，只有 Keycloak 負責驗證帳密，舊的帳密登入、Google 登入、Apple 登入及更新權杖流程都會停用。現有使用者須透過 `/bff/auth/oidc/login` 重新登入。

## 原生 OAuth 與共用播放介面

`examples/bff` 模組掛載於同一個程序，提供 Flutter Web 所需的 BFF 路由。本服務也保留原生應用程式的 OAuth 流程，並提供 Flutter 網頁版、iOS 與 Android 共用的播放介面。

原生應用程式使用 `GET /hazard/api/db_management/oauth/authorize`、`POST /hazard/api/db_management/oauth/token`、`GET /hazard/api/db_management/me` 與 `POST /hazard/api/db_management/oauth/revoke`。服務只接受採用 S256 的 PKCE 請求，且用戶端與重新導向網址必須符合設定檔中的配對。存取權杖的有效期限為 15 分鐘。更新權杖每次使用後都會輪替，服務會追蹤同一系列的權杖，以偵測舊權杖遭重複使用的情況。

使用者在原生應用程式輸入公司的一次性啟用碼後，應用程式會先呼叫下列 API。

```text
POST /hazard/api/deployment-registry/v1/enrollments/exchange
```

成功回應只包含 `deployment_id`。應用程式接著在登入前，使用該識別碼取得部署設定。

```text
GET /hazard/api/deployment-registry/v1/deployments/{deployment_id}
```

部署登錄服務使用獨立路由，位於 `/db_management` 與 `/bff` 之外。此路由不讀取 Authorization 標頭、Cookie、CSRF 權杖或更新權杖，只回傳一份含九個欄位、經 Ed25519 簽章且有效期限最長 24 小時的文件。Nginx 必須將公開路徑轉送到監聽 8005 連接埠的同一個程序，由 `/deployment-registry/` 路由處理。完整部署契約與 Nginx 設定片段請參閱相鄰 Construction-Hazard-Detection 專案的 `deploy/tenant-deployments/README-zh-tw.md`。

租戶管理員與超級管理員可針對目前登入的部署環境建立、列出或撤銷一次性裝置邀請碼。

```text
POST   /hazard/api/db_management/deployment-enrollment-codes
GET    /hazard/api/db_management/deployment-enrollment-codes
DELETE /hazard/api/db_management/deployment-enrollment-codes/{id}
```

POST 請求的內容只接受有效期限，例如 `{"expires_in_minutes":30}`，範圍為 1 至 1440 分鐘。只有建立成功的 POST 回應會顯示新邀請碼，且僅顯示一次。GET 回應與稽核紀錄都不會顯示邀請碼或其驗證值。網頁版須透過 `/bff/db_management/deployment-enrollment-codes` 呼叫。BFF 會依 HttpOnly Cookie 辨識工作階段、取得後端保存的權杖，並驗證 POST 與 DELETE 請求的 Origin 標頭及 CSRF 權杖。

原生應用程式透過 `/hazard/api/db_management/` 下的播放介面觀看直播。Flutter Web 則透過已驗證身分的 BFF 代理服務呼叫對應路徑。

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

單鏡頭播放會回傳 `mode: "single"` 與 `hls_url`。多鏡頭牆則回傳 `mode: "multi_stream"`、`layout: "responsive"` 與 `items[*].preview_hls_url`。`hls_url` 和 `preview_hls_url` 都指向固定位址的播放清單，網址帶有短效媒體權杖 `mt`。`streaming_web` 回傳播放清單時，會在每個影音片段的網址加上相同的 `mt`，讓網頁版與原生播放器能以相同方式播放 HLS，無須分別處理 Cookie 與 Bearer 標頭。

多鏡頭牆的請求可只指定工地，也可明列鏡頭名稱。

```json
{
  "site": "Site A",
  "cameras": ["Cam 1", "Cam 2"],
  "profile": "overlay"
}
```

多鏡頭牆固定使用獨立的低位元率 `preview` 預覽串流，並與單鏡頭高畫質串流使用不同的 HLS 路徑。`profile` 只決定是否顯示辨識結果。若要後端在畫面上繪製結果，請使用 `"overlay"`。使用者關閉「顯示辨識結果」時，請使用 `"clean"`。單鏡頭工作階段一律使用高畫質串流（`detail`）。

`POST /api/playback/sessions/renew` 的請求內容為 `{"id":"..."}`。續期只會延長既有媒體存取授權的有效期限，`hls_url` 與 `items[*].preview_hls_url` 均維持原值。用戶端續期成功後應沿用現有播放器。

舊版供網頁與原生應用程式使用的媒體工作階段公開 API 已移除。Flutter 可直接開始播放，無須先透過 Cookie 或 Bearer 權杖建立媒體工作階段。多鏡頭牆最多可指定 24 個不重複的鏡頭，不支援萬用字元。即時影像介面只會回傳已啟用 `recognition_enabled` 的串流設定。

若使用第三方登入，請將下列選用設定加入既有的 `[identity]` 區段，避免重複宣告。

```toml
[identity]
GOOGLE_WEB_CLIENT_ID = "860473757501-c1gtkrqr4lsa52vgoq7vclprm8atjvtv.apps.googleusercontent.com"
GOOGLE_IOS_CLIENT_ID = "860473757501-s53qldp7i294qbg1ia8aq822oa0rudj2.apps.googleusercontent.com"
GOOGLE_ANDROID_CLIENT_ID = "860473757501-088t4flpgv0kdds6pu4a5m1fntamf1ht.apps.googleusercontent.com"
APPLE_TEAM_ID = "5DU8R27949"
APPLE_KEY_ID = "NGC4QBS7ZY"
APPLE_SERVICE_ID = "com.changdar.visionnaire.signin"
APPLE_BUNDLE_ID = "com.changdar.visionnaire"
APPLE_REDIRECT_URI = "https://changdar-server.mooo.com/hazard/api/db_management/auth/apple/callback"
APPLE_PRIVATE_KEY_PATH = "config/secrets/apple/AuthKey_NGC4QBS7ZY.p8"
```

## 忘記密碼

無論電子郵件地址是否已註冊，`POST /password/forgot` 一律回傳相同的回應。

```json
{
  "message": "If the email exists, a reset link has been sent."
}
```

若該地址對應到使用者，後端會產生一次性重設權杖，只將 SHA-256 雜湊值存入 PostgreSQL，有效期限由 `PASSWORD_RESET_TOKEN_TTL_SECONDS` 決定。後端透過 Brevo 寄出重設連結 `APP_PUBLIC_URL/reset_password?token={raw_reset_token}`。

`POST /password/reset` 接受連結中的原始權杖與新密碼。重設成功時，系統在同一筆交易中將該權杖標記為已使用並更新密碼，隨後透過 Redis 撤銷現有的本機工作階段。

## 串流設定與執行環境

主偵測流程會讀取已啟用辨識的串流設定，並在各串流指定的工作時段內執行偵測。

```text
database stream_configs -> main.py -> src/stream_processor.py
```

主要設定欄位包含下列項目。

- 串流來源網址與顯示名稱。
- 工地標籤與串流識別碼。
- 模型識別碼 `model_key`，對應模型檔案 `models/pt/best_<model_key>.pt`。
- 辨識開關 `recognition_enabled`。關閉後仍會保留攝影機設定，但不會啟動影像擷取、辨識或違規事件處理。
- 各偵測項目的開關與警示門檻。
- 工作時段。
- 透過 MediaMTX 發布原始影像或含辨識標註影像的選項。

部署多部攝影機時，建議使用資料庫模式管理設定。如此一來，更新串流設定時就無須調整本機 JSON 設定或修改 `main.py`。

## 帳號復原與工作階段升級

若沿用既有的身分驗證資料庫，請先在相同的服務環境執行以下指令，再啟動新版服務。

```bash
python -m examples.identity.migrations
```

指令會沿用身分驗證服務的 `SQLALCHEMY_DATABASE_URI` 或 `DATABASE_URL` 連線設定，建立帳號操作用的權杖資料表，並擴充 `users.status` 欄位長度，以保存 `pending_admin_approval`。平時啟動服務只會檢查資料庫結構版本。全新安裝若明確設定 `AUTO_CREATE_SCHEMA=true`，則會在建立基本資料表後一併初始化這項結構變更。

信箱驗證與密碼重設改用 PostgreSQL 保存權杖雜湊值。已取得舊版 Redis 連結的使用者須重新申請連結，原本使用本機 JWT 工作階段的使用者也須重新登入。OIDC 與 BFF 的工作階段沿用原有格式。帳號資料快照不再保存 Bearer 權杖或會變動的工作階段清單。更新權杖的輪替及工作階段撤銷均透過 Redis 原子操作處理。

系統會區分郵件已寄出、遭拒與結果不明三種狀態。寄送逾時時，連結仍然有效，系統不會自動重寄。密碼更新與一次性權杖的使用紀錄會在同一筆交易中提交。若 Redis 暫時無法使用，系統會保存待撤銷紀錄並重試，避免遺漏應撤銷的工作階段，或因重試而誤撤銷新登入的工作階段。
