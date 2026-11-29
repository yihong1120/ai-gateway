# 使用者與認證核心

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

本套件負責帳號、登入、授權、權杖與工作階段。`examples.db_management.app:create_app` 會在管理應用程式中掛載這些路由，瀏覽器端則由 `examples.bff` 銜接。原先散在 `examples.auth` 與管理應用程式中的認證模組已整併至此。既有 HTTP 路徑、資料格式、Cookie、權杖宣告、環境變數和資料表名稱均沿用。安裝、測試與封裝方式見[開發指南](../../CONTRIBUTING.md)。

| 位置 | 職責 |
| --- | --- |
| `accounts/` | 建立及管理帳號、連結登入方式、管理密碼、復原帳號、驗證電子郵件與保存同意紀錄 |
| `sessions/` | 處理登入、簽發與驗證 JWT，以原子操作更新及撤銷權杖，並保存與清理瀏覽器工作階段 |
| `providers/` | 驗證 OIDC／Keycloak 與社群登入身分，處理原生應用程式的登入交易 |
| `authorization/` | 管理群組、功能權限與預設工地存取權 |
| `routers/`、`schemas/` | 定義對外 HTTP 路由與資料契約 |
| `settings/`、`config.py` | 為每個應用程式建立一份具型別的設定快照 |
| `runtime.py`、`lifespan.py` | 管理各應用程式的認證資源，以及資源的建立與釋放 |
| `models/`、`database.py` | 集中註冊 SQLAlchemy 模型，共用商務模型與資料庫連線 |
| `redis_pool.py`、`redis_counters.py`、`cache.py` | 共用 Redis 連線、以原子操作限制請求頻率，以及快取帳號資料 |
| `adapters/` | 整合宿主應用程式，包含透過 `webui.verified_user` 查詢目前登入的使用者 |

SQLAlchemy 與 Redis 資源隨應用程式啟動及關閉。模型沿用同一份 Base 與中繼資料，模組搬移無須遷移資料庫。管理應用程式負責播放服務及工地媒體清理。

`providers/subjects.py` 的 `linked_subject` 會從已受信任的身分連結取出原始使用者識別碼（subject）。JWT 與 OIDC／Keycloak 憑證由供應者模組驗證。`adapters/webui.py` 只在查詢使用者時載入 Open WebUI。宿主沿用既有的 Filter、Valves 與請求本文的身分檢查，再將驗證過的識別碼交給用量服務。

## 權杖與工作階段

- **本機帳密登入**使用 PostgreSQL 的一次性權杖復原帳號及驗證電子郵件。Redis 管理工作階段，並偵測已輪替的更新權杖是否遭到重複使用。
- **OIDC 登入**由設定的 Keycloak 或其他 OIDC 身分供應者負責認證，本套件驗證憑證並連結本機帳號。
- **BFF 工作階段**使用共用儲存空間。瀏覽器介面處理 Cookie、CSRF 防護、重新導向與代理請求所需的權杖更新。
- **公司 AI 裝置憑證**由 `examples.company_ai_access` 獨立管理，使用者的更新權杖另有自己的輪替紀錄。

## 維護與驗證

修改登入、帳號復原、權杖更新或身分契約時，請一併核對相鄰後端與 Flutter 用戶端。採用 Keycloak 的後端繼續由 Keycloak 管理身分。適用範圍與測試要求見[跨專案認證契約](../../docs/authentication-cross-repo.md)及[離線驗證](../../CONTRIBUTING.md#離線驗證)。各服務的環境設定與啟動方式見[服務索引](../README-zh-tw.md)。
