# Visionnaire 聊天服務

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

Rust 服務提供 `/api/visionnaire/chat/v1` 下既有的八項操作。它向目前 WebUI 的 OIDC 身分提供者驗證 Visionnaire 的 RS256 bearer 權杖，確認唯一且有效的 WebUI 帳號、Function 與模型權限，再把對話儲存至宿主既有的 PostgreSQL 聊天資料表。提交時固定 company-agent 佇列所用的擁有人、計費 subject、輸入、NAS／EIP 帳號版本及歷史。工作完成、發布至聊天室及孤立資料核對仍需可處理該工作的 worker。

程序讀取原 WebUI 與 company-agent 環境，包括 `DATABASE_URL`、`DATA_DIR`、`COMPANY_AGENT_DATABASE_URL`、`EIP_DATABASE_URL`、`OPENID_PROVIDER_URL`、`COMPANY_AGENT_VISIONNAIRE_AUDIENCE`、`OPENAI_API_BASE_URLS` 與 `OPENAI_API_KEYS`。將 `DATA_DIR` 設為實際的 WebUI 目錄。啟動前完成原 PostgreSQL 資料庫遷移，並沿用 WebUI 的本機檔案掛載與存取控制設定。用 WebUI 的 `STORAGE_PROVIDER` 選擇本機、S3、GCS 或 Azure。雲端上傳會將儲存服務的 URI 存入 WebUI 檔案資料表。提交時依已驗證的擁有人、聊天室與檔案 ID 取得附件，從設定的儲存桶或容器讀取物件，核對大小及記錄的 SHA-256 後才發布私有工作快照。

S3 使用 `S3_BUCKET_NAME`、`S3_KEY_PREFIX`、`S3_REGION_NAME`、`S3_ENDPOINT_URL`、`S3_ADDRESSING_STYLE`、`S3_USE_ACCELERATE_ENDPOINT`、`S3_ENABLE_TAGGING` 及 WebUI 或 AWS 憑證設定。GCS 使用 `GCS_BUCKET_NAME` 搭配 `GOOGLE_APPLICATION_CREDENTIALS_JSON` 或物件儲存程式庫的 Google 憑證探索機制。Azure 使用 `AZURE_STORAGE_ENDPOINT`、`AZURE_STORAGE_CONTAINER_NAME`，搭配 `AZURE_STORAGE_KEY` 或受控識別。若使用自訂 Azure 端點主機名稱，請將 `AZURE_STORAGE_ACCOUNT_NAME` 設為簽署請求的帳號。四種模式均以本機回送的 TLS 模擬服務與測試身分驗證。正式雲端憑證與身分鏈需在部署環境驗證。

瀏覽器與私有監聽服務各自設定。例如原 WebUI 宿主監聽 28080 時，在 Rust 服務原本的環境中加入以下設定。

```sh
RUST_VISIONNAIRE_CHAT_LISTEN=127.0.0.1:18082 visionnaire-chat
WEBUI_PORT=8080 COMPANY_AGENT_VISIONNAIRE_PORT=28082 \
  RUST_WEBUI_HOST_PORT=28080 RUST_WEBUI_PRIVATE_HOST_PORT=18082 openwebui-listener
```

在管理 BFF 環境設定 `BFF_CHAT_API_URL=http://127.0.0.1:28082/api/visionnaire/chat`。只有私有監聽服務會將 `/api/visionnaire/chat` 轉送到原生服務。兩個 Rust 程序都監聽本機回送位址。提供給使用者的 BFF 路徑仍為 `/bff/chat/v1`。

從 repo 根目錄建置一般執行檔，以暫存 PostgreSQL、支援 TLS 的 OIDC 服務、擁有人與模型授權及原始佇列遷移測試。

```sh
cargo build --manifest-path rust_codes/Cargo.toml -p visionnaire-chat
PYTHONPATH=. /path/to/gateway-validation-env/bin/python \
  rust_codes/crates/visionnaire-chat/tests/http_contract.py rust_codes/target/debug/visionnaire-chat
```

原版 WebUI 的模型連線也可提供 `official_document_processor`。請建立由管理員持有的有效公文模型，並授予使用者讀取權限。在新站的部署設定 `[webui]` 區段配置 `RUST_EIP_DOCUMENT_VALVES_FILE` 與 `OFFICIAL_DOCUMENT_LITELLM_API_KEY`。聊天服務讀取設定檔，背景執行器使用模型金鑰，兩個服務須能存取同一本機上傳目錄。系統會從使用者已儲存的訊息核對附件。有附件時會執行固定的公文匯出流程。沒有附件時，可回覆同一聊天室中尚未逾時的期限選擇。重送相同訊息會取得原本的工作及下載檔。

## 原版 Open WebUI 的 Rust 模型連線

串流聊天會顯示目前的工作階段。排隊時可看到同一帳號前方有幾筆工作，下載大型 NAS 簡報時會顯示已收到的檔案百分比，之後再顯示擷取投影片文字的狀態。重新整理聊天室可讀回已儲存的狀態與答案。

已從 Open WebUI 0.13.5 的一般聊天入口驗證。原版 WebUI 提供登入及聊天介面，Rust 提供模型清單、一般與串流回覆、工作入列及執行。啟動群組時使用 `native run --rust-only`，同時選取 `chat`、`worker` 和 `listener`。若直接執行各二進位檔，請將 `RUST_WEBUI_NATIVE_MODELS=true`、`RUST_AGENT_NATIVE_ONLY=true` 設在 chat，並以 `--native-only` 啟動 worker。

1. 在原版 WebUI 新增一條伺服器端 OpenAI 相容連線，URL 填 `http://127.0.0.1:18082/v1`，API key 填一把專用的隨機金鑰（至少 32 個可列印非空白 ASCII 字元）。只在此連線及 Rust chat 的 `RUST_WEBUI_PROVIDER_KEY` 保存這把金鑰。
2. 在該連線的自訂 headers 設定下列 JSON。WebUI 會依已登入的使用者與目前聊天填入變數。Rust 用這些 ID 重新查詢帳號、模型授權與已儲存的聊天分支。
3. 以 WebUI 管理員建立或確認 `company_work_assistant` 的啟用狀態和讀取授權。原生連線的每個模型資源都須由有效管理員持有。可在 WebUI 的模型管理頁或 `POST /api/v1/models/create` 設定，模型 ID 對應此連線的 ID，`base_model_id` 可為 null。切換 stock WebUI 的原生模型連線時，在 WebUI 主機設定 `ENABLE_FUNCTIONS=false`。保留既有公文 Pipe 的啟用資料，讓 Rust worker 核對政策與舊工作的版本。Rust worker 和 chat 使用的 `OPENAI_API_BASE_URLS` 與 `OPENAI_API_KEYS` 指向實際 LiteLLM 及一般使用者計費金鑰。
4. 要使用「我的今日額度」，在 chat 設定 `RUST_WEBUI_USAGE_FUNCTIONS=1` 和下方列出的唯讀用量設定，並啟用且授權 `my_daily_usage` 模型。要讓一般聊天模型也使用 Rust 核對的計費身分，可在 `RUST_WEBUI_BILLED_MODELS` 填入逗號分隔的 LiteLLM 模型 ID，並保留既有的 WebUI 模型讀取授權。這些模型應只在此連線列出，避免有另一個入口繞過驗證。若原預算 Filter 使用自訂的 `oidc_provider`，請將 chat 的 `RUST_WEBUI_BILLING_PROVIDER` 設為相同名稱（預設 `oidc`）。一般模型會依該來源重新核對個人額度，支援 SSE、Chat Completions 取樣及工具格式。若使用 stock WebUI 預設的管理員存取權，管理員能使用清單中尚未建立工作區記錄的上游模型。已停用的模型仍會拒絕，普通使用者須獲准讀取由管理員持有且已啟用的模型。

```json
{
  "X-Company-WebUI-User": "{{USER_ID}}",
  "X-Company-WebUI-Chat": "{{CHAT_ID}}",
  "X-Company-WebUI-Message": "{{MESSAGE_ID}}",
  "X-Company-WebUI-User-Message": "{{USER_MESSAGE_ID}}",
  "X-Company-WebUI-Task": "{{TASK}}"
}
```

工作助理從伺服器儲存的訊息讀取指令。chat 與受支援的委派模式可接續本人同一聊天室中已完成的文字工作。使用者斷線後，已接受的工作繼續執行。按原版 WebUI 聊天室的停止按鈕，會取消本人在該聊天室排隊中及執行中的公司助理工作。也可到工作台只取消選取的工作，重送同一個未改動的訊息會讀取同一筆工作。純 Rust 模式會在入列前檢查原生 worker 是否就緒、歷史來源、帳號綁定與可處理的工作種類。已排隊的舊工作保留其順序。[跨服務測試](../../tests/native_only_stack.py)

## Open WebUI 公司助理 Pipe

在原 WebUI 宿主與 visionnaire-chat 中，將 RUST_AGENT_PIPE_SOCKET 設為相同的絕對 socket 路徑，放在服務帳號持有且權限為 0700 的目錄。用 crates/eip-workbench/host 下的 eip_workbench_host:create_app 工廠函式啟動 WebUI。已安裝的 company_work_assistant Pipe 呼叫本機 Function ABI。Rust 在固定工作內容前會核對宿主目前的帳號、唯一的計費 subject、模型授權、已儲存的聊天分支與附件擁有人。私有 socket 也可追蹤已接受的工作。即使結束聊天回應，已接受的工作仍會留在佇列。瀏覽器 TCP 監聽服務未開放私有提交與追蹤操作。

## 每日用量 Pipe 與預算 Filter

在原 WebUI 宿主工廠與 Rust 聊天服務中，同時設定 `RUST_WEBUI_USAGE_FUNCTIONS=1` 與 `RUST_AGENT_PIPE_SOCKET`，並沿用公司助理 Pipe 的絕對 socket 路徑及服務帳號。以 `ai-gateway native run chat` 或一般執行檔啟動原生服務，保留已登入的 WebUI 宿主及其已啟用的 Function。WebUI 載入時，工廠依 ID 與儲存的原始碼識別 repo 的原版 `my_daily_usage` 和 `keycloak_subject_budget`。自訂 Function 則由宿主照原本方式載入。

Filter 依目前資料庫的連結核對已驗證的 WebUI 使用者與 `oidc_provider` 設定，拒絕無法唯一判定或衝突的計費身分，並設定原請求物件的 `user` 欄位。每日用量 Pipe 需要有效使用者與每日用量模型的讀取權限，包含從群組繼承的權限。它使用該 WebUI 安裝的 `LITELLM_USAGE_BASE_URL`、受限的 `LITELLM_USAGE_READER_KEY`、`LITELLM_DAILY_BUDGET_USD` 及 `AI_USAGE_LOCAL_MODEL_NAMES`，以 Rust 產生個人用量帳本。查詢以臺北時區的當天為準，最多檢查十頁。結果不完整會明示並省略餘額。這些私有 socket 操作只接受宿主已驗證的擁有人 ID 與 inlet 的計費欄位。公開 AI 用量 API 仍以自己的 OIDC 與管理員授權控管存取。

契約測試使用已安裝 Open WebUI 套件的動態 Function 載入器、宿主資料庫遷移、實際帳號查詢、受保護的 Unix socket 及隔離的 LiteLLM 用量模擬服務，並將產生的報表與原版 Python 實作比對。

```sh
cargo build --locked --manifest-path rust_codes/Cargo.toml -p visionnaire-chat
PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=. /path/to/openwebui-env/bin/python \
  rust_codes/crates/visionnaire-chat/tests/usage_functions_contract.py rust_codes/target/debug/visionnaire-chat
```
