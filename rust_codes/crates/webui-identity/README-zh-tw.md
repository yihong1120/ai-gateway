# Open WebUI 帳號同步

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

此服務實作公司維護的六個瀏覽器帳號端點。原版 Open WebUI 宿主驗證傳入的工作階段，並負責連帶刪除本機關聯記錄。Keycloak 驗證目前的帳號憑證。設定中指定的 Visionnaire 管理服務提供既有的 `/internal/openwebui/users` 契約。身分與密碼請求使用屬於已驗證 WebUI 帳號的加密 OAuth 工作階段。服務沿用 WebUI 資料庫結構及更新權杖時使用的鎖，傳給 Visionnaire 的憑證只限伺服器持有的 Keycloak 存取權杖。

設定 `DATABASE_URL`、`WEBUI_URL`、`OPENID_PROVIDER_URL`、`OAUTH_CLIENT_ID`、`OAUTH_CLIENT_SECRET`，以及原有的 `OAUTH_SESSION_TOKEN_ENCRYPTION_KEY` 或 `WEBUI_SECRET_KEY`。已設定 Redis 時，`REDIS_URL` 與 `REDIS_KEY_PREFIX` 要與原宿主一致。此服務只監聽回送位址。將 `COMPANY_AGENT_WEBUI_URL` 指向未載入公司身分覆寫功能的第三方 WebUI 宿主。`RUST_VISIONNAIRE_IDENTITY_BASE` 預設為 `http://127.0.0.1:8005`。

```sh
COMPANY_AGENT_WEBUI_URL=http://127.0.0.1:28080 RUST_WEBUI_IDENTITY_LISTEN=127.0.0.1:18083 webui-identity
RUST_WEBUI_HOST_PORT=28080 RUST_WEBUI_IDENTITY_BASE=http://127.0.0.1:18083 openwebui-listener
```

變更密碼後，服務會輪替 WebUI 儲存的工作階段識別值，並清除待完成的多因素驗證。WebUI 會拒絕使用舊識別值的 HTTP 與 Socket.IO 活動。閒置連線會在宿主下次驗證憑證時關閉。目前的第三方宿主僅開放管理員執行立即中斷所有連線的操作。

以下指令會以暫存 PostgreSQL、Redis、透過回送位址提供 TLS 的 Keycloak，以及兩個模擬 HTTP 上游，測試實際執行檔的契約。

```sh
cargo build --manifest-path rust_codes/Cargo.toml -p webui-identity
uv run --python 3.11 --no-project --isolated --with 'psycopg[binary]==3.3.4' --with cryptography \
  python rust_codes/crates/webui-identity/tests/http_contract.py rust_codes/target/debug/webui-identity
```
