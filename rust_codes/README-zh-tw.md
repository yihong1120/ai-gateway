# AI Gateway 的 Rust 實作

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

這個 Cargo workspace 涵蓋模型代理、身分服務、瀏覽器 BFF、聊天、Agent、MCP、公文及部署 CLI。各服務可在 loopback 獨立啟動，並沿用既有 PostgreSQL、Redis、金鑰與 HTTP 資料格式。2026 年 11 月 28 日，正式站的 WebUI 擴充、Agent 與 EIP 工作器、模型閘道、用量 API 與 MCP 服務已切換至 Rust 執行檔。使用 `native run --rust-only` 可啟動 11 個 Rust 服務程序，透過獨立的原版 Open WebUI 登入與操作。混合模式可續跑舊 LangGraph 工作，並承載站方自訂的 Python Function。

原版 WebUI 的公文模型會核對已儲存訊息與附件擁有者，再交給 Rust 佇列處理。執行器會依公文原頁分組、產出 PDF 及可編輯的 Word，並核對行事曆依據。重送同一則訊息會沿用原本的工作及輸出收據。一般 Agent 也能依送件時的 NAS 與 EIP 綁定，讀取本人有權使用的檔案與公文。

## 架構與入口

Cargo crate 依可部署服務與共用協定劃分，服務內沿用原 repo 的業務名稱。例如 management-api 的身分、BFF 與資料管理各有自己的目錄與路由入口。要改帳號復原，可從 identity 的路由找到處理函式。要改瀏覽器 session，可直接查看 bff。單一服務的契約測試在該 crate 的 tests，跨服務案例放在 workspace 的 tests。[身分路由](crates/management-api/src/identity/mod.rs) · [BFF 路由](crates/management-api/src/bff/mod.rs) · [資料管理路由](crates/management-api/src/db_management/mod.rs)

| 原 repo | Rust 元件 | 可執行的工作 |
| --- | --- | --- |
| [examples/company_ai_access](../examples/company_ai_access) | [model-gateway](crates/model-gateway/README-zh-tw.md) · [company-ai-protocol](crates/company-ai-protocol) · [company-ai-assets](crates/company-ai-assets) | 模型推論、串流、裝置與 PKCE 註冊、權限、網路限制、安裝檔及金鑰撤銷。協定涵蓋 Chat Completions、Messages 與無狀態 Responses。舊裝置資料可用 model-gateway import-sqlite 預覽與離線移轉。 |
| [identity](../examples/identity) · [bff](../examples/bff) · [db_management](../examples/db_management) · [deployment/registry](../examples/deployment/registry) | [identity](crates/management-api/src/identity) · [bff](crates/management-api/src/bff) · [db_management](crates/management-api/src/db_management) · [registry](crates/management-api/src/registry.rs) · [gateway-oidc](crates/oidc) | 本機帳密與復原、信箱驗證、Google／Apple 登入與連結、Keycloak exchange、瀏覽器 BFF、CSRF、PKCE、代理與串流。管理端涵蓋人員與群組、租戶與部署、一次性邀請、工地、攝影機與播放授權。 |
| [examples/ai_usage](../examples/ai_usage) | [ai-usage](crates/ai-usage) | 個人用量與管理員帳本，逐頁讀取 LiteLLM、依使用者與群組限制可見資料，彙整使用量及費用。 |
| [examples/openwebui](../examples/openwebui) · [identity/adapters](../examples/identity/adapters) | [openwebui-listener](crates/openwebui-listener) · [webui-identity](crates/webui-identity/README-zh-tw.md) | 分開瀏覽器與私有 Visionnaire 的 HTTP／WebSocket 入口，提供公文頁與聊天資源。Company AI bridge 使用 WebUI session 跟原生權限檢查，傳遞模型串流及安裝包。身分覆寫服務用已驗證的 WebUI session 連到 Keycloak／Visionnaire，執行開帳、管理與改密碼。 |
| [company_agent/api](../company_agent/api) · [openwebui/functions](../examples/openwebui/functions) | [visionnaire-chat](crates/visionnaire-chat/README-zh-tw.md) | 私有聊天 API，在 WebUI 聊天室保存對話，驗證模型權限，依擁有人保存上傳與附件快照，將工作排入 Agent 佇列。原版 WebUI 也能作為 OpenAI 相容客戶端，經 Rust 提供一般模型、公司工作助理與每日額度。 |
| [company_agent](../company_agent) | [company-agent](crates/company-agent/README-zh-tw.md) | 角色模型、工具、委派、Office 檔案及命令列。company-agent-http 提供工作台、接續與恢復、來源預覽、成果下載、NAS 及容量查詢。company-agent-worker 持有獨佔排程鎖，執行當前可原生處理的工作，其他工作由相容執行器處理。 |
| [company_mcp](../company_mcp) | [company-mcp](crates/company-mcp/README-zh-tw.md) · [company-netask](crates/company-mcp/netask) | 公開 MCP 與私有 authority 提供 16 個工具、OIDC introspection、個人授權、確認及稽核。NAS／EIP 查詢驗證擁有人與綁定版本。需排入佇列的工具也依賴對應的工作執行器。 |
| [official_document_workflow](../examples/official_document_workflow) | [document-workflow](crates/document-workflow) · [eip-workbench](crates/eip-workbench/README-zh-tw.md) | 公文來源／OCR、內容依據檢核、可編輯 Word、行事曆 CSV 與 EIP 格式驗證、加密分析紀錄、輸出收條、工作排程及斷點續行。工作台提供本人的文件、附件、手動工作、行事曆預覽與確認。 |
| [examples/deployment](../examples/deployment) · [company_agent/deployment](../company_agent/deployment) | [deployment-cli](crates/deployment-cli/README-zh-tw.md) · [workflow-schema](crates/workflow-schema) | ai-gateway check、exec、compose、migrate 使用既有 TOML 區段與 Compose 專案。native run 可一併啟動外部 Open WebUI 宿主與選定的 Rust 服務。native dev 另處理 DEV 資料隔離、角色核對、專用 gateway 與 TCP relay。workflow-schema 檢查或升級 Agent v6 與 EIP v12，identity-schema 處理身分 v1。 |

推論流量從 model-gateway 過 LiteLLM 到模型供應商。瀏覽器的管理與播放請求經 management-api 的 BFF，使用登錄的 deployment origin、tenant 與 revision 綁定 session。工作台用 Open WebUI 驗證登入，從原生服務讀寫使用者自己的資料。模型呼叫使用伺服器核對過的計費身分。瀏覽器會用到的 HTML、JavaScript、CSS 與用戶端安裝資源沿用原 repo 的檔案，讓兩種後端共用同一份資產。

## 執行與驗證

從 repo 根目錄執行，這次驗證使用 Rust 1.93.1。各服務使用設定檔內對應區段。以下指令只建置與測試。

```sh
cargo build --locked --workspace --all-features --manifest-path rust_codes/Cargo.toml
cargo test --locked --workspace --all-features --manifest-path rust_codes/Cargo.toml
```

若要產生純 Rust 版本，建置時關閉 Cargo 的預設功能。這會從 worker 排除舊工作所用的 Python 執行器及其三個內嵌模組。要維護有既有 LangGraph 工作的安裝，預設建置會保留 `company-agent/python-compat`。`--all-features` 則供兩種模式交叉驗證使用。

```sh
cargo build --locked --workspace --no-default-features --release --manifest-path rust_codes/Cargo.toml
```

完整契約驗證另需本機 PostgreSQL 工具、Redis、OpenSSL、Poppler、LibreOffice 及原 repo 的 Python 套件。Office 容器案例需要 Docker 與既有的 eip-office 映像；公文模型契約使用本機 python:3.14-slim，或設定 EIP_TEST_PYTHON_IMAGE 指定相容映像。WebUI 啟動測試使用 bubblewrap 建立獨立網路。完整背景工作回歸另需含 Open WebUI 與 LangGraph 的 Python 環境。以一般使用者執行，下列入口使用獨立暫存資料庫、測試金鑰與 loopback 替身。

```sh
BENCH_AGENT_PYTHON=/path/to/openwebui-env/bin/python \
    /path/to/gateway-validation-env/bin/python rust_codes/tests/regression.py
```

純 Rust 組合測試遮蔽本 repo 的 Python 服務原始碼，啟動 11 個 Rust 服務與獨立的原版 Open WebUI，從公開入口登入，將同一聊天室的兩輪工作交給原生 worker，檢查既有答案、計費身分、SSE 重送與 EIP 權限。完成上述 release 建置後，可單獨執行 `python rust_codes/tests/native_only_stack.py --release --no-compat`，額外檢查 worker 執行檔未嵌入舊的三個 Python 模組。完整回歸也會只複製 Rust workspace 與瀏覽器靜態資產，移除所有 Python 檔案，再以離線模式對 16 個 Cargo 套件執行 release 編譯檢查。測試使用與完整回歸相同的 Python 環境。[純 Rust 組合測試](tests/native_only_stack.py)

混合部署的隔離回歸則從同一組 12 個服務程序驗證實際 WebUI 登入、使用者的 EIP 工作台與 MCP worker 就緒狀態；另比對管理端的 90 組 HTTP 方法／路徑，以及用量管理的 48 個回應案例。日曆套件共 362 個測試，另逐筆比對 200 組模型判讀與 46 組 EIP 傳輸格式。本次另用暫存 PostgreSQL 驗證原 Gateway 身分、帳號恢復、BFF、登錄與播放契約，通過 79 項及 56 個子測試。相鄰後端的 OIDC 與 BFF 通過 68 項及 11 個子測試。本次選取的 Flutter 套件在 VM 通過 61 項，另以 Chrome 通過瀏覽器專用案例，確認使用 CSRF 且不建立 bearer header。[服務組合測試](tests/composed_host.py) · [日曆相容性測試](crates/eip-workbench/tests/calendar_contract.py)

身分跨 repo 行為依現有認證設計。Construction-Hazard-Detection 使用 Keycloak／OIDC，Flutter 的 web 及 native 流程分別使用 cookie／CSRF 與 bearer。此實作額外將群組管理員的待審名單限定於本人所屬租戶，保留管理員帳號名稱的大小寫變體，並在外部身分服務負責帳密時停用本機帳密發證。[跨 repo 認證契約](../docs/authentication-cross-repo.md)

身分／BFF 與 Company AI 的發行原始碼包也可由 Rust CLI 建立，供既有安裝端使用。identity-bundle 會驗證內容、權限允許的路徑及清單，再依 SHA-256 放入版本目錄。

新環境可用 workflow-schema agent upgrade 與 workflow-schema eip upgrade 建立或升級服務自己的資料表。兩者預設指令 check 只檢查版本。全新環境可用 workflow-schema agent init-keys 與 workflow-schema eip init-keys 建立必要金鑰。指令檢查私有目錄、原子寫入，且在有既存加密資料時要求恢復原金鑰。identity-schema upgrade 處理已存在的 identity tables，management-api 的 AUTO_CREATE_SCHEMA 可用於空白資料庫。BFF 入口應覆寫 Host、X-Forwarded-Proto，並在 X-Forwarded-For 最右側填入它實際收到連線的來源 IP。

Rust 部署 CLI 可使用既有 TOML 的設定啟動指定的一組服務。服務名稱、loopback 位置、反向代理與資料庫設定請見 [啟動說明](crates/deployment-cli/README-zh-tw.md)。一般聊天的純 Rust 連線設定見 [WebUI 程序與模型連線](crates/visionnaire-chat/README-zh-tw.md#原版-open-webui-的-rust-模型連線)。使用 native run host listener chat worker eip 會讓宿主以 eip_workbench_host:create_app 啟動，並由獨立 worker 持有既有工作排程鎖。分開部署時在宿主設 RUST_AGENT_EXTERNAL_WORKER=1。一般 WebUI 聊天室使用的 RUST_AGENT_PIPE_SOCKET 必須與 visionnaire-chat 設定相同，放在服務帳號擁有的 0700 目錄。原生 worker 的 RUST_AGENT_WEBUI_EVENT_SOCKET 可指向宿主同一個 RUST_EIP_HOST_SOCKET，即時更新已開啟的聊天室。

### 執行時仍需要的元件

- LiteLLM、Keycloak、Open WebUI、PostgreSQL、Redis、Office／OCR 引擎與實際 NAS／EIP 屬外部依賴。正常入口的 Rust 版本可以獨立測試這些介面的行為。
- 同一個聊天室可接續先前已完成的工作。原生工作器支援循序與平行委派、自動恢復已記錄的工具結果，以及由本人確認的存檔。新工作的來源可包含聊天附件、授權資料夾、NAS、EIP 和管理員核准的唯讀 MCP。舊 LangGraph v31 工作若已完成，Rust 可驗證部分加密終態並補寫結果。切換前需讓仍有待執行節點的舊工作由原執行器完成。[工作器與復原條件](crates/company-agent/README-zh-tw.md)
- 純 Rust EIP 工作台直接透過原版 WebUI 驗證登入，管理短期或已保存的 EIP 帳號、文件與附件。已有 Python 宿主的部署可保留相容模式。公文語意判讀、來源核對、Word 產出與付費收據的實作在 document-workflow。具體入口與支援的輸出類型見 [EIP 工作台](crates/eip-workbench/README-zh-tw.md)。
- 本人確認的 MCP 公文分析可由 Rust worker 執行。純 Rust 模式依相符的 worker 租約接受新操作，模型規劃與期限核對計入本人額度。獨立 Rust 工作台可每小時掃描 EIP 文件匣，交付讀回驗證的 PDF 和 Word，並依原文匯入行程、核對專案分享名單及按帳號設定夾帶 PDF。[排程模式](crates/eip-workbench/README-zh-tw.md#每小時掃描與排程交接)[MCP 設定與測試](crates/company-mcp/README-zh-tw.md)
- 正式 Google／Apple／Keycloak、實際郵件送達、公司 NAS 或 EIP 的正式寫入、Windows 簽章與正式環境升級沒有納入本次測試。

正式站切換後，原版 Open WebUI 負責瀏覽器與登入，個人額度、模型權限、檔案讀寫、工具執行及工作排程由對應的 Rust 服務處理。公司裝置登錄已從 SQLite 匯入獨立 PostgreSQL 資料庫。上線後已確認 HTTPS、WebSocket、資料庫與 MCP 就緒狀態。正式站的 MCP EIP 傳輸仍依原管理設定停用；個人核准的付費公文流程已在隔離環境通過端到端驗收。[服務整合驗收](tests/native_only_stack.py)

## 效能結果

### 非串流模型代理

使用同一 CPU、同一 PostgreSQL、相同授權資料與本機 LiteLLM 替身。兩個正常 HTTP 入口交錯執行各五輪，每輪暖機後執行 240 個請求，並行數為 8。表中數字是各輪結果的中位數。

| 實作 | 吞吐量（請求／秒） | P95 延遲 |
| --- | ---: | ---: |
| Python | 397.44 | 20.601 ms |
| Rust release | 2,137.85 | 9.157 ms |

本次純 Rust release 的吞吐量為 Python 的 5.38 倍，前一次相同方法量到 3.66 倍。測量包含資料庫及權限檢查、HTTP 轉送與回應，上游使用固定答案。[重現測試](crates/model-gateway/tests/compare.py) · [重跑方式](crates/model-gateway/README-zh-tw.md)

正式版執行檔另以四個 CPU、64 個並行請求測試。每種實作跑三輪，每輪 224 個請求，使用隔離的 PostgreSQL 和回傳固定答案的模型服務。取各輪中位數，Rust 為每秒 204.09 個請求、P95 為 738 毫秒。Python 為每秒 200.48 個請求、P95 為 789 毫秒。[重現測試](crates/model-gateway/tests/compare.py)

### 具有持久化的單輪 Agent 工作

原 Python 服務常駐，Rust release 程序於每筆樣本承領前啟動。兩邊使用相同的 PostgreSQL、使用者、模型請求及結構化完成工具。每種模擬模型等待時間各量 40 次，另有 3 次暖機，執行順序交錯。從 worker 領取工作量到資料庫記錄終止狀態，不含排隊與聊天訊息送達。

| 上游等待 | Python v31 P50 / P95 | Rust release P50 / P95 |
| --- | ---: | ---: |
| 0 ms | 122.647 / 142.052 ms | 7.392 / 8.392 ms |
| 100 ms | 229.527 / 280.546 ms | 109.031 / 111.410 ms |
| 1,000 ms | 1,144.054 / 1,240.399 ms | 1,009.999 / 1,018.445 ms |

上游等待一秒時，端到端工作執行的中位時間縮短約 134 毫秒（11.7%）。每次確實呼叫一次模型，完整模型請求一致，也都有資料庫寫入及加密檢查點。Python 保存通用的 LangGraph 狀態，Rust 保存此工作類型的專用狀態。另一組測試量測下表的三回合委派。真實模型生成與大型 OCR 批次的改善幅度尚未量得。[重現測試](crates/company-agent/tests/worker-contract.sh)

### 三回合委派工作

協調 Agent 將一個無附件工作委派給知識 Agent，取得報告後再呼叫一次模型完成交付。每個工作恰好送出三份模型請求，工具定義、訊息和計費用量相同，依工作產生的識別碼經正規化後比對。每組各 20 筆，另有 2 次暖機。計時使用與單輪表相同的持久化起訖點。

| 每次模型等待 | Python v31 P50 / P95 | Rust release P50 / P95 |
| --- | ---: | ---: |
| 0 ms | 320.623 / 404.205 ms | 14.594 / 16.202 ms |
| 250 ms | 1,233.929 / 1,449.648 ms | 773.563 / 835.546 ms |
| 1,000 ms | 3,405.632 / 3,791.663 ms | 3,020.090 / 3,042.633 ms |

每輪等一秒時，三回合的中位時間縮短 386 毫秒（11.3%）。這包含角色派工、三次 HTTP 往返與 PostgreSQL 進度／結果寫入。上下游服務、硬體及工作類型不同時，加速幅度也會改變。[重現測試](crates/company-agent/tests/worker-contract.sh)
