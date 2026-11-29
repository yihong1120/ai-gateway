# Company AI 模型存取服務

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

本服務將既有的 Company AI Chat Completions、Responses 及 Anthropic Messages 請求轉送至設定的本機回送 LiteLLM 服務。Chat Completions 的兩個路徑別名均可使用。Rust 代理保留 SSE 事件格式，每次請求都以已註冊的裝置金鑰、登錄租約、目錄成員資格與模型授權驗證身分。LiteLLM 收到員工的虛擬金鑰及登錄的 subject 後，會依該員工的預算控管用量。

瀏覽器與原生用戶端路由支援裝置註冊、PKCE 交付及確認、依目前角色授權、政策查詢、裝置列表及撤銷。背景 worker 會核對租約並處理上游待封鎖的金鑰。安裝頁靜態檔、允許下載的安裝程式、Flutter 入口及網路存取端點皆採用相同的推論網路政策。若在原始碼目錄外執行，請將 RUST_MODEL_GATEWAY_WINDOWS_DIR 指向現有已簽章的 Windows 發行目錄。

全新安裝會在私有目錄初始化既有的第 1 版資料庫結構與 Fernet 金鑰。重新啟動時會檢查登錄金鑰指紋。舊安裝若只使用 SQLite，可用 `model-gateway import-sqlite` 預覽資料筆數及快照雜湊。兩個服務都停止後，執行 `model-gateway import-sqlite --apply` 會驗證原有密封金鑰、匯入空的 PostgreSQL 登錄資料庫、逐筆核對並保留 SQLite 檔案。服務與原 Python 應用程式使用相同的 PostgreSQL 獨佔執行租約。請載入既有的 company_ai_access 環境設定區段，使用 RUST_MODEL_GATEWAY_LISTEN 指定監聽位址，預設為 127.0.0.1:18013。

```sh
cargo build --release --manifest-path rust_codes/Cargo.toml -p model-gateway
ai-gateway exec company_ai_access -- rust_codes/target/release/model-gateway
cargo test --manifest-path rust_codes/Cargo.toml -p model-gateway
rust_codes/crates/model-gateway/tests/postgres-contract.sh
```

## 回復到 SQLite 服務

先停止兩個版本的閘道，沿用原本的登錄資料庫設定與私有 `access.key`。在私有目錄中選一個尚未使用的檔名，執行 `model-gateway export-sqlite /private/rollback/access.sqlite3`。指令取得兩個服務的執行鎖，逐筆核對目前 PostgreSQL 資料、加密金鑰、流量限制及稽核序號。輸出報告包含各表筆數、稽核序號上限與快照的 SHA-256 摘要。

切換資料庫期間維持停止服務。將原 SQLite 檔案連同 journal 或 WAL 檔案一併封存，再以權限 0600 將驗證通過的匯出檔安裝為 `AI_ACCESS_STATE_DIR/access.sqlite3`，搭配原本的金鑰，啟動 SQLite 服務。匯出檔會保留切換至 PostgreSQL 之後新增的裝置註冊與撤銷紀錄。

## 本機效能測試

測試以使用 Unix socket 的暫存 PostgreSQL、TLS 目錄模擬服務及本機回送的 LiteLLM 模擬服務，執行 Python 與 Rust 的正式 HTTP 入口。每輪先暖機成員查詢與持續連線，再量測限流、裝置檢查、時間戳寫入、請求格式驗證、HTTP 轉送、用量歸戶及回應。兩種服務交錯執行，每輪都重新啟動。預設固定使用同一顆 CPU，Rust 使用一個 Tokio worker。加上 `--all-cpus` 可讓兩種服務使用測試程序可用的所有 CPU，Rust 也會為每個邏輯 CPU 啟動一個 Tokio worker。上游回傳固定的 JSON 回覆，數字反映非串流代理的處理成本。

```sh
uv run --python 3.12 --frozen --no-dev --extra company-ai-access \
  python rust_codes/crates/model-gateway/tests/compare.py \
  rust_codes/target/release/model-gateway --requests 240 --concurrency 8 --rounds 5
```

在開發主機以並行數 8 各執行五輪，每輪 240 個請求。各輪吞吐量的中位數為 Python 每秒 397.44 個請求，純 Rust release 為 2,137.85 個。各輪 P95 延遲的中位數分別為 20.601 ms 與 9.157 ms。負載產生器與服務在同一台主機執行。實際模型生成、廣域網路延遲、使用者介面耗時與正式流量模式需另行量測。[重現測試](tests/compare.py)

## Open WebUI 瀏覽器橋接

Rust 瀏覽器監聽服務啟動時設 `AI_ACCESS_ENABLED=true`，並指定 gateway 的數字型回送位址 `AI_ACCESS_BRIDGE_URL` 及共用的 `AI_ACCESS_BRIDGE_KEY`，即可處理 `/api/company-ai/` 與 `/company-ai/`。提供原 WebUI 宿主的 `DATABASE_URL` 與 `DATABASE_SCHEMA` 以處理瀏覽器管理請求。服務向原宿主驗證使用者工作階段，查詢該啟用帳號的唯一 OIDC subject，再依宿主及資料庫的目前角色確認管理員身分。裝置初始化與推論各自使用既有的憑證協定。

使用者直接連線時，監聽服務以實際 TCP 連線來源作為用戶端 IP。若在本 repo 的本機反向代理後方，請在監聽服務設 `RUST_WEBUI_AI_PROXY_PEER=127.0.0.1`。反向代理須在每次橋接請求的 `X-Forwarded-For` 最右方加入觀察到的用戶端位址。監聽服務只取最後一個位址，並要求連線來自指定的代理。gateway 在處理安裝設定、安裝檔、Flutter、裝置或驗證後的操作前，都會檢查推論網路政策。橋接金鑰只放在 gateway 與監聽服務的環境。

監聽服務提供 WebUI 設定頁、`AI_ACCESS_FLUTTER_DIR` 中的 Flutter 檔案，以及 `RUST_MODEL_GATEWAY_WINDOWS_DIR` 中的發行檔案。模型回覆透過瀏覽器連線串流傳送。Visionnaire 的私有連線只提供聊天路由。

```sh
cargo build --locked --manifest-path rust_codes/Cargo.toml -p openwebui-listener -p deployment-cli -p workflow-schema -p model-gateway
uv run --python 3.11 --no-project --isolated --with 'psycopg[binary]==3.3.4' \
  python rust_codes/crates/openwebui-listener/tests/company_ai_bridge.py rust_codes/target/debug/openwebui-listener rust_codes/target/debug/ai-gateway
```

使用 `ai-gateway native run --company-ai-bridge listener gateway` 一起啟動 gateway 與監聽服務。[部署 CLI](../deployment-cli/README-zh-tw.md)
