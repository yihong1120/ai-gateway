# Company Agent

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

在 workspace 下執行。模型端點預設為 `http://127.0.0.1:4000/v1`，自訂相容端點使用 `--base-url`。用 `LITELLM_API_KEY` 提供呼叫者本人的模型金鑰。以下命令會向端點傳送指令，模型要求讀取附件時會送出相應內容。

```sh
printf '%s\n' '摘要 note.md 的第一行' | cargo run -p company-agent -- --model my-model --delegate knowledge --attach ./note.md
```

預設只對話。用 `--role reviewer` 等參數直接執行指定角色，或逐一用 `--delegate` 開放主協調可委派的角色。每批獨立工具並行執行。角色使用各自的系統提示，子角色只收到原始任務、委派與指定上下文。文字附件於工作開始時讀入記憶體；`read_file` 及 `search_files` 依角色權限讀取本次明確提供的 TXT、MD 或 CSV。附件讀取結果包含來源 SHA-256 與行號。開放指定檔名後，document 角色可產出 DOCX、PPTX、TXT、CSV、MD，data 可產出 XLSX，reviewer 可重新開啟本次成果校核。每次用一個 `--output ./檔名` 指定可新增的輸出，已存在的檔案會被拒絕。檔案產製成功即保存，即使後續模型失敗仍可取得。執行時未連接 NAS、EIP、公開搜尋、CAD、資料庫 checkpoint 或人工核准工作流。

可用 `--config routing.json` 固定各角色模型、思考等級、輸出上限與逾時。專用設定只接受以下欄位；登入、核准或工作持久化政策由服務層持有。

```json
{"model_name":"default-model","role_models":{"knowledge":{"model":"reader","reasoning_effort":"low","max_tokens":1024,"request_timeout_seconds":60}},"max_steps":40,"model_timeout_seconds":60}
```

所有角色共用每工作模型步數額度。不自動重試模型請求。CLI 印出最終文字，失敗回傳非零退出碼。整合測試在 loopback 模擬模型，實際呼叫 HTTP、執行委派及文字讀取。

## 工作台 HTTP

`cargo run -p company-agent --bin company-agent-http` 在 `COMPANY_AGENT_HTTP_LISTEN`（預設 `127.0.0.1:18091`）提供既有 `GET /agents/jobs`、`GET /agents/jobs/{id}`、`POST /agents/jobs/{id}/cancel` 與 `GET /agents/artifacts/{id}`。服務向管理員設定的 `COMPANY_AGENT_WEBUI_URL`（預設 `http://127.0.0.1:8080`）驗證瀏覽器目前的帳號與角色，使用原有 PostgreSQL `COMPANY_AGENT_DATABASE_URL` 與 `COMPANY_AGENT_DB_SCHEMA`，需先套用既有 Agent schema。請將 WebUI URL 直接指向主機服務，設定 EIP_DATABASE_URL 或 EIP_AUTOMATION_KEY_FILE 時，公文成果會從既有 EIP 加密收條直接核對擁有人、工作與刪除狀態；未配置 EIP 公文目錄時，服務會回查原有 WebUI 工作端點。

寫入採用既有 `EIP_WEBUI_ORIGIN` 和 `X-Company-Action: 1` 檢查。取消會原子更新持久化佇列並驅動既有 outbox，背景 worker 會收到取消意圖。參見下方背景執行器的部署條件。可用 `tests/postgres-contract.sh` 建立短期獨立 PostgreSQL，套用專案遷移並驗證兩個帳號的授權邊界、取消及檔案校驗。

## NAS 連線

對於本人已授權 NAS 資料夾內的 PPTX，可以直接問「這份簡報內容是什麼？」。檔案超過 20 MB 且在 2 GiB 以內時，Rust 工作器會將檔案串流到磁碟，核對版本後依投影片順序擷取文字。同一工作翻頁時會重新確認 NAS 下載權限，再使用已下載的檔案。讀取範圍為投影片文字，圖片、影音與講者備忘稿不在其中。每個工作器同時最多保留兩份大型簡報，使用 `/var/tmp` 的匿名暫存檔，下載前須有比檔案大小多 1 GiB 的可用空間。

同一位使用者透過同一版本的綁定平行讀取時，會共用一次 DSM 登入。工作器在讀取前與回傳結果前，會各自確認每筆工作的授權。最後一筆讀取完成後才登出。

瀏覽器可用 `GET /agents/nas` 列出本人的連線，並用 `POST /agents/nas/bind`、`/agents/nas/test`、`/agents/nas/unlink` 綁定、測試及解除。以 `COMPANY_AGENT_NAS_URL` 固定 Synology 的 HTTPS 身分；管理員可設定 `COMPANY_AGENT_NAS_CONNECT_URL` 指向可驗證的 HTTPS 連線位址。程序讀取部署提供的 `DATA_DIR/company_agent/nas.key`（32 bytes，0600），沿用既有 owner/revision AES-GCM 密文及 PostgreSQL 綁定。測試成功時僅回傳 DSM 核准的共享資料夾名稱與路徑。輸入沒有伺服器位址或任意 DSM 操作欄位。

下列測試建立隔離 PostgreSQL、模擬 WebUI 和使用暫時 CA 的 DSM，涵蓋同一帳號的登入、登出、限流、金鑰格式、綁定版本及並行解除。

```sh
cargo build --manifest-path rust_codes/Cargo.toml -p company-agent --bin company-agent-http
PYTHONPATH=. uv run --python 3.11 --no-project --isolated --with 'psycopg[binary]==3.3.4' --with cryptography \
  python rust_codes/crates/company-agent/tests/nas_contract.py rust_codes/target/debug/company-agent-http
```

## 單次模型呼叫實測

同一台主機以 loopback 模擬模型、固定輸入與回答，各路徑各預熱 3 次，每個延遲條件各量 40 次並隨機交錯。兩邊均為 1 次模型請求、4096 個輸出 token 上限、無串流、無重試或備援。

| 模擬模型延遲 | Python v31 P50 / P95 | Rust 記憶體 Agent P50 / P95 |
|---|---:|---:|
| 0 ms | 53.926 / 59.837 ms | 0.274 / 0.519 ms |
| 100 ms | 162.400 / 168.692 ms | 100.676 / 100.860 ms |
| 1000 ms | 1062.049 / 1068.909 ms | 1001.356 / 1001.819 ms |

Python 的實際 LangGraph 執行包含 PostgreSQL 加密 checkpoint、預算與工作結果，含預熱共寫入 129 筆工作、645 筆 checkpoint、387 筆 blob 及 129 筆模型嘗試。Rust 使用已啟動的 release 程序與記憶體狀態，未寫資料庫。Python 的訊息為 726 bytes 且傳 max_completion_tokens，Rust 使用較長的協調提示共 15,553 bytes 且傳 max_tokens。模擬模型沒有真實推理成本，此表僅量測兩條指定路徑。完整數據、環境版本、建置雜湊與原始樣本見 [重現測試](tests/agent-ab.sh)。以原專案的 Python 環境設 BENCH_AGENT_PYTHON，執行 tests/agent-ab.sh --runs 40 --warmup 3 --delays 0 100 1000 可重測。


## 持久化背景執行器

cargo run -p company-agent --bin company-agent-worker 取得與原排程器相同的獨佔 PostgreSQL lease。純 Rust 委派模式只要有兩個工作名額，同一帳號就能同時執行兩筆獨立的具名檔案讀取。兩筆工作可以在同一聊天室，也可以引用同一則已完成的回答。寫入檔案、使用其他工作流程或恢復中斷工作的請求，會依序獨佔該帳號的執行時段。所有帳號共用設定的工作與模型名額。啟動前需完成目前 Company Agent v6 schema 遷移。一般模式依工作分派原生 Rust 執行器或 v31 相容程序。停止原排程器後再切換，保留原有私人狀態及金鑰。

獨立部署可用 `cargo build --locked --release -p company-agent --bin company-agent-worker --no-default-features`。這個版本從執行檔移除舊的 Python 執行器，啟動時預設只承領能用 Rust 完成的工作。混合版使用預設的 `python-compat` 功能。測試 `tests/worker-contract.sh --compiled-native` 會檢查 release 執行檔，以 PostgreSQL 文字與附件工作驗證承領次序，並偵測啟動直譯器的嘗試。

- 既有 COMPANY_AGENT_CONFIG 設 orchestration_mode 為 chat、WebUI 使用 PostgreSQL、DATA_DIR 已有私有的 company_agent/checkpoint.key，且 OPENAI_API_BASE_URLS 和 OPENAI_API_KEYS 指定單一模型連線時，新的純文字對話工作使用 Rust。符合條件的工作無附件、參考工作、綁定的 NAS／EIP 或指名辦公檔案，原始指令限 9,900 字。Gemini chat 依原服務契約轉換工具 schema 並保存已付費的簽名工具歷史。
- 原生執行器對照當下 WebUI 帳號與 OIDC subject，以本人計費呼叫同一個 complete_job 工具。它沿用工作、模型嘗試、預算與 outbox 表，另將可以明確恢復的對話以 AES-256-GCM 加密存入 rust_agent_chat_v1，綁定本人、工作、計費身分及設定。失敗保留已使用的模型次數。一般中斷工作需要使用者明確恢復。完整 v31 加密 LangGraph checkpoint 與原生 checkpoint 有各自的執行器。
- 純 Rust 執行可用 cargo run -p company-agent --bin company-agent-worker -- --native-only；該模式持有相同的獨佔排程 lease，只領取相容工作。工作台能直接讀取原生結果。原生模式會依資料庫命名空間、來源收條鎖及註冊狀態回收逾期的孤立快照。其他工作類型由一般混合模式提供。--drain 會在當下可執行的工作都完成後退出。
- 混合 worker 在啟動時會載入原版 Python Agent 服務、角色圖和工作台資源，即使當次只執行純文字工作。原生執行器可用、私有收條目錄已建立，且兩個程序從資料庫連線與來源根目錄算出的範圍一致時，Rust 負責快照回收。其餘情形由已有的 Python 維護工作執行。每次啟動只啟用一個快照回收器。
- 預設混合模式用 COMPANY_AGENT_GRAPH_PYTHON 或 --python 指定現有 OpenWebUI／LangGraph 環境。請在可匯入原 repo 模組的位置啟動。需要執行舊圖節點、完整角色工具、附件與公文等工作使用私有子程序。該程序只收到工作 ID 與擁有人，再從 PostgreSQL 讀取原輸入。以上量測中的記憶體 Agent 僅代表 CLI 路徑。
- tests/worker-contract.sh 建立拋棄式 PostgreSQL、真實 WebUI schema 與測試身分，在 loopback 模型驗證 v31 恢復、原生新工作、已用預算、原生明確恢復、執行中取消和撤權。以 BENCH_AGENT_PYTHON 指定有專案相依套件的 Python。

### 同等計費的持久化工作

以正式的 PostgreSQL 工作格式、有效的 WebUI OIDC 帳號、同一個模型使用額度與完成工具重測。兩邊送給模擬模型的完整 JSON（含提示詞、工具 schema、身分、選項）雜湊相同，各條件各測 40 次並各預熱 3 次，採隨機交錯。起點是工作被承領的時間，終點是共用資料庫 trigger 看見終態，涵蓋工作保存與模型額度，未計等候排程及聊天 outbox 發布。

| 模擬模型延遲 | Python v31 P50 / P95 | Rust 持久化對話 P50 / P95 |
|---|---:|---:|
| 0 ms | 122.647 / 142.052 ms | 7.392 / 8.392 ms |
| 100 ms | 229.527 / 280.546 ms | 109.031 / 111.410 ms |
| 1000 ms | 1144.054 / 1240.399 ms | 1009.999 / 1018.445 ms |

本次工作均以一次 complete_job 回應待補資料。Python 保存通用 v31 圖狀態，Rust 保存這條對話專用的加密狀態。Rust 每個樣本執行新的 release 程序，啟動時間在承領前；Python 原本服務常駐。實際資料及編譯雜湊見 [重現測試](tests/worker-contract.sh)。使用原專案 Python 環境執行 tests/worker-contract.sh --benchmark /tmp/durable-ab.json 可重測。

### 三回合專責委派

同一個新工作由主協調委派 knowledge，子角色以 complete_assignment 回報，最後由主協調以 complete_job 結束。兩邊都使用 PostgreSQL 預算、本人身分與加密 checkpoint。測試比對三次完整模型請求，只統一每個工作隨機產生的工具 ID，並比對所有穩定的公開結果欄位。各上游延遲每臂暖機 2 次、隨機交錯量測 20 次。下表是整筆工作的時間，起訖與上一表相同。

| 每次模型延遲（三次呼叫） | Python v31 P50 / P95 | Rust 原生委派 P50 / P95 |
|---|---:|---:|
| 0 ms | 320.623 / 404.205 ms | 14.594 / 16.202 ms |
| 250 ms | 1233.929 / 1449.648 ms | 773.563 / 835.546 ms |
| 1000 ms | 3405.632 / 3791.663 ms | 3020.090 / 3042.633 ms |

每次模型等待一秒時，三回合中位時間縮短 385.542 毫秒（11.32%）。這次使用同一部開發主機上的 loopback 模擬上游。資料包含所有樣本、編譯雜湊及三份模型請求的合併雜湊；用 tests/worker-contract.sh --benchmark-roles /tmp/roles-ab.json 可重測。[重現測試](tests/worker-contract.sh)

## 管理員容量與 EIP 健康

`GET /agents/capacity` 驗證原 WebUI session 的管理員角色，再查詢目前 Agent schema 的排隊數。原 dispatcher 仍在 WebUI 時，該程序提供所在程序的執行中工作、模型、OCR 與 EIP 資源數。使用獨立 Rust worker 時，可將 `RUST_AGENT_WORKER_METRICS_LISTEN=127.0.0.1:18094` 設於 worker，並在 company-agent-http 設 `RUST_AGENT_WORKER_METRICS_BASE=http://127.0.0.1:18094`。模型或 OCR 的執行中數目各自屬於所在程序，`worker.models` 與 `worker.compatibility` 保留原生與相容 worker 的實際值。`company_agent.mutation_locks` 在原生模式計量本工作台處理寫入時所取得的鎖。

將 `RUST_AGENT_EIP_METRICS_BASE=http://127.0.0.1:18093` 設於 company-agent-http，可從 EIP workbench 的管理員限定內部路由讀取公文處理資源。WebUI 宿主提供目前 EIP、模型、OCR admission 與 scheduler 健康，EIP workbench 另計 `eip.native_manual` 的實際執行及等待數，`eip.manual_tasks` 合計宿主與工作台的未完成手動工作。使用兩個原生 metrics URL 時，容量 API 直接查兩個擁有計數的程序。配置中的來源無法取得時會回報服務不可用。EIP 的管理員 `GET /api/v1/eip/health` 回傳 scheduler、cleanup 和 outputs 的狀態、成功、失敗、最後心跳與重試資訊。

以與 NAS 合約測試相同的 Python 環境執行 `tests/capacity_contract.py rust_codes/target/debug/company-agent-http`（測試路徑完整名稱為 `rust_codes/crates/company-agent/tests/capacity_contract.py`）。EIP 工作台整合測試位於 `rust_codes/crates/eip-workbench/tests/manual_contract.py`。

### 聊天室公文與 Office 交付

WebUI 的 `official_document_processor` 會將本人上傳的附件送入 `company_agent.web_jobs`。純 Rust worker 接下 `kind='document'` 工作後會核對聊天分支、檔案版本、模型權限及公文政策。回覆依文號分組，分別列出主文與附件的 PDF、可編輯 Word 和檔名。共用附件會列在各自的公文組，連到同一份檔案。有已驗證的行程時，另附 CSV 下載與 EIP 預覽匯入連結。使用者可以在同一聊天室確認從來源辨識的行程，再下載 CSV。每一輪會重新檢查目前的授權與原檔。[公文執行器](src/bin/dispatcher/document_worker.rs) · [WebUI 驗證案例](../../tests/native_document_jobs.py)

公司工作助理可用 `delegated` 或 `hybrid` 模式製作新檔。協調者先以 `plan_delivery` 登記檔名及內容需求，再委派專責角色產檔。驗收會重新開啟草稿，核對指定文字、工作表名稱、順序、儲存格型別及數值。審閱者須獨立讀取這一版檔案，協調者才能以完整的成果 ID 交付。本人可從 `/agents/artifacts/{id}` 下載，取得的位元組可用 SHA-256 驗證。[Office 工作流程](src/bin/dispatcher/office_delivery.rs) · [原版 WebUI 端對端測試](../../tests/native_office_jobs.py)

修改既有 Excel 檔案時，工作必須先讀取原簿，再將來源路徑、SHA-256 和工作表順序登記於交付計畫。編輯器會核對指定儲存格的原值及型別，保留未修改的封裝檔案，並清除已失效的公式、圖表及計算鏈快取。新建含公式及圖表的報表時，worker 會檢查公式，在無網路環境執行 LibreOffice Calc，並重新開啟檔案核對計算值與圖表數量。[原簿修改測試](../../tests/native_workbook_jobs.py) · [計算報表測試](../../tests/native_report_jobs.py)

### 委派工作讀取私人來源

純 Rust worker 可讀取本次上傳附件，以及同一個 WebUI 聊天分支中已結束工作的附件。模型以 `uploads` 或 `history_1` 為根目錄，使用 `input_1.docx` 等相對路徑。工作指令會列出顯示名稱與實際路徑。歷史產出會依所有人、引擎工作 ID 與 SHA-256 核對。文件閱讀支援 PDF、DOCX、PPTX、XLSX、TXT、Markdown 與 CSV。PNG、JPEG 與單頁 PDF 可送至已設定的 OCR 或影像分析服務。

工作帶有 NAS 或 EIP 綁定時，worker 在模型呼叫前、執行工具時及回傳成果前核對使用者與原綁定版本。EIP 專責角色可查詢文件匣、行事曆與單筆行程，也能列出或閱讀附件。工作台連結使用限定該工作的來源代碼。新附件會保存提交時的雜湊。歷史附件會核對登錄清單，並將驗證後的雜湊保存在加密 checkpoint。[角色與工具執行](src/bin/dispatcher/bound_roles.rs) · [附件權限與讀取](src/bin/dispatcher/bound_uploads.rs)

EIP 專責角色每項工作最多可準備四份不同的私人行事曆 CSV 草稿。CSV、綁定版本與可重用的工具回條會在同一個資料庫交易中保存。Reviewer 讀取相同版本後，協調角色才能結束交付。工作台先向本人顯示草稿預覽，收到相符的短效權杖與本人確認後才將行程送至 EIP。[草稿交易](src/calendar_drafts.rs) · [本人預覽及確認](../eip-workbench/src/calendar.rs)

EIP 專責角色可透過本人的模型額度處理簽核附件。每批最多五個 PDF 或 Word 檔案，每項工作最多兩批。執行器會重新核對附件，再依簽核文件分組。相同附件與指令重送時沿用原先的私人檔案。Reviewer 會開啟產出的 Word，並核對 PDF 原文讀取紀錄與實際交付檔案的 SHA-256。匯入行事曆 CSV 仍須由本人在工作台預覽及確認。[本人計費公文處理](src/bin/dispatcher/mcp_analysis/agent.rs) · [WebUI 驗收測試](../../tests/native_agent_documents.py)

批次上傳會記錄每組公文所使用的原始附件。若其中一份掃描件需要 OCR 而服務無法使用，已核對的其他公文仍可輸出 PDF 與 Word。缺少完整來源的公文組會列出警示，並略過行事曆產製。長文件分段閱讀時保留原始行號與字元位置，再次處理時可沿用已核對的閱讀回條。[批次處理流程](../document-workflow/src/interactive_batch.rs)

### 實際工作執行範圍

| 工作 | 排程與執行 | 可恢復狀態 |
|---|---|---|
| 帶有私人來源的委派工作 | 純 Rust worker 讀取已登錄的附件，依被委派角色提供授權範圍內的工具。 | 加密保存專責角色工具往返、原始來源雜湊、綁定版本及工具回條。 |
| 新的相容 chat 對話 | Rust 領取佇列、驗證 WebUI 來源身分、呼叫模型、檢查 complete_job 與提交結果 | PostgreSQL 中的本人加密狀態、工作預算與已送模型次數 |
| Gemini chat | Rust 轉換 provider 工具 schema，使用工作本身的穩定工具 ID，將回傳的 thought signature 接回下一輪的 assistant/tool 訊息 | 已保存回饋的工作重啟後使用同一個簽名 |
| 無附件的 delegated／hybrid 工作 | Rust 提供同一模式、同一角色的原版模型提示及工具規格。主協調可直接完成工作，也可依序或一次委派七種專責角色，可重複同角色。每個子工作以本人額度執行，結果按原委派順序交回 | PostgreSQL 保存 AES-GCM 角色歷史、實際模型回應、角色報告、工具回條及計費步數 |
| 長歷史的相容 chat 對話 | Rust 使用原本的摘要提示、觸發門檻、保留尾段、summary 選模與額度，再進行主協調呼叫 | 已成功的摘要與計費收條會先存入資料庫 |
| 模型提交不合規的結構化路徑 | Rust 將工具回饋與已用步數持久化，再要求模型修正；傳輸錯誤交回人工恢復 | 以相同 engine job 及剩餘詢問次數繼續 |
| 需要額外工具或分工契約的 delegated／hybrid，以及已有 v31 活動節點的工作 | Rust 排程器交由 LangGraph 子程序，該程序執行角色編排、核准及各工具的權限檢查；新 DOCX／XLSX 產製，以及 DOCX／PPTX 與純文字來源抽取使用限制資源的 Rust 子程序 | 使用原 v31 checkpoint、工具收條、預算、核准與成果資料 |
| `mcp_analysis` | 純 Rust worker 執行本人已確認的公文分析。混合模式沿用領域執行器。 | 綁定版本、個人模型額度、附件成果與行事曆預覽。 |
| `document` | 純 Rust worker 處理 WebUI 公文上傳以及同一聊天室的行程確認。 | PostgreSQL 保存個別檔案的交付收條與聊天室的待確認資料。 |
| 使用 v31 checkpoint 的進行中產檔、核准與發布工作 | 由 v31 相容執行器繼續已保存的工具步驟。 | 沿用原有 v31 工具回條與核准狀態。 |
| v31 已寫入終態結果或初次執行的待核准提案、工作台狀態尚未更新即中斷 | Rust 依擁有人及 engine job 核對並恢復已寫入的工作台狀態 | 保留既有結果或原本提案；恢復工作台不額外呼叫模型 |
| v31 純 chat 的加密終點已提交，jobs.result 尚未寫入 | Rust 解密當前 checkpoint 版本的 AES/EAX 通道，核對 OIDC 本人、工作 ID、完成工具回條、已用步數與 LangGraph 終點後重建公開欄位 | 限沒有待執行節點、額外工具／來源／草稿、子任務與額外付費分析的工作；資料不符時保留原狀 |

有 PostgreSQL WebUI 身分資料庫的混合 worker，沿用原 SDK、個人授權、模型路由、工具 schema 和 v31 checkpoint。每一個公司工作角色、摘要及個人付費分析送出的 HTTP body 透過私有 Unix socket 交給 Rust，Rust 重新核對承領中的工作、有效的本人及唯一的 OIDC subject，直接連線至原本設定的 LiteLLM。連線關閉會取消等待中的 HTTP 請求；429 與其他上游錯誤直接交回原本的 SDK。Rust 限制單次請求與回應為 64 MiB。已由本人確認的 MCP 計費分析同樣由 Rust 送出。每次送出前確認工作、付費步數、操作與來源清單、MCP client 及授權世代，以及現行 EIP 綁定。使用其他 WebUI 身分資料庫的相容工作仍使用其既有傳輸。worker-contract.sh 限制相容程序直接連到測試模型，並從假上游驗證真正的取消斷線及單次 429。

無附件的 delegated／hybrid 工作沿用正式工具表。delegated 主協調看到七個委派、三個交付管理工具及 complete_job；hybrid 主協調另有十三個辦公工具。knowledge、data、document、research、engineering、eip、reviewer 各自擁有角色原有的工具規格。也可設定專責分工、授權資料夾與外部 MCP 來源。模型可按 role_models 分流，執行器也保留 purpose_models 和 model_profiles 的原政策。含 model_profile 的工具依設定順序顯示完整目錄。Gemini 角色使用同一份 provider schema 轉換，資料庫保留 canonical 工具 ID 與上游簽名，傳回模型時組合。支援同一聊天室、同一 WebUI 帳號及 OIDC subject 的文字歷史。參考工作須已結束且沒有檔案或網路來源。根目錄按原順序列出 uploads 與 history_N，語意摘要沿用原本人額度；續跑時再次確認前輪工作及來源。原始指令最多 9900 字，加上來源後需在 10000 字內。指定交付辦公檔案的工作可使用上述原生產檔、驗收及審閱流程。

Rust 以相同工作 ID、本人身分和 PostgreSQL 預算計費。每回合可派一項或多項純文字子工作，支援 flexible 分工的 work_key、completed／needs_input／blocked 子報告，以及引用同角色先前未完成委派的 resolves_assignments。多個請求共用模型並行上限。每個結果依擁有人、計費身分、工作、政策、母回合、工具索引及計費步數分別加密，交回主協調的順序與其原始工具清單一致。工作中斷時保留已收回覆。本人明確恢復後會重用這些回覆，未收到回應的請求會使用新的計費步數重試。

混合模式將讀寫檔案、外部操作、證據憑據、實體交付、修訂，以及含有未支援工具的工作交回原 v31 圖。當整批委派的需求或額度必須由原圖處理時，在發出子角色模型請求前移交。若子角色先回傳了領域工具，會將已收到的每份模型回應連同其委派識別帶入對應節點。純 Rust 模式以原生的產檔、審閱與核准流程處理新工作。若歷史工作仍在舊 LangGraph 節點內，需使用原執行器續跑。既有單項收條可繼續恢復。

可用 `tests/worker-contract.sh --parallel` 重跑真實 PostgreSQL、loopback 模型與兩組工作入口的差分測試。涵蓋不同順序完成的重複角色、同角色補做、冷移交、429、交換密文、模型並行上限、執行中取消和終止程序後的明確恢復。新增的文字分支情境包括短／長歷史、已完成前輪的答案與工作根目錄，以及帶歷史的冷移交。原生測試為 Python 指定不存在的執行檔。

tests/role_worker_contract.py 以正式 Python 與 Rust worker 比對八個依序委派、七種角色、共十七次的完整模型請求，並比對所有穩定的公開結果。獨立案例涵蓋 Gemini 混合模式、第二個專責角色在已計費後的冷移交、正式 config.production.json 的各角色、輔助模型目錄與用途路由，以及交接前變更角色模型或目錄順序時的拒絕。這些契約測試與上面的三回合效能量測使用不同的工作。

設定 RUST_AGENT_WORKER_METRICS_LISTEN 為固定的 127.0.0.1 位址及埠即可提供 GET /capacity。回應分別列出本排程器的公司工作、公文執行數、原生模型請求，及相容程序的模型、公文與 OCR 資源使用情況。


### 設定專案資料夾

在 `roots` 為各資料夾設定短名稱 `name`、專案絕對路徑 `path`、`model_access` 與 `readers`、`writers` 的 WebUI 使用者 ID 清單。只有在允許模型處理且本人列於 `readers` 時，才能搜尋資料夾或讀取指定檔案。寫入者也必須列於 `readers`。送出工作時，伺服器會記錄本人授權資料夾的指紋。工作器讀取資料及再次呼叫模型前，都會核對送出時的授權、目前設定與實際掛載的目錄。

文件角色可用 `propose_publish` 提出將草稿存入可寫資料夾的申請。工作台會顯示目的位置與草稿摘要值並暫停工作。本人可透過既有的 `POST /agents/jobs/{key}/resume` 核准或拒絕。核准後只會建立新檔，目的位置若已有檔案會保留原檔。拒絕後草稿仍然保留。若程序在記錄寫入決定後、確認完成前中斷，申請會停在 `committing`，供人工核對。Synology 共用資料夾維持唯讀。公開入口驗收使用暫存專案目錄測試這些流程。[資料夾驗收測試](../../tests/native_folder_jobs.py)

### 外部唯讀 MCP

在 Agent 設定檔的 `mcp_servers` 為每台伺服器指定 `name`、固定的 `url`、以及 `allowed_tools`。知識角色使用工作擁有人目前的 WebUI OIDC 登入授權讀取，也會保留來源與查詢時間。伺服器必須明確標示工具為唯讀，且不具破壞性。執行前會重新比對工具定義；若有異動，工作會回報工具錯誤。測試涵蓋授權目錄、SSE 回應、來源以及權限定義變更。[WebUI 與 MCP 整合測試](../../tests/native_federation_jobs.py)
