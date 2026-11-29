# EIP 公文工作台

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

`eip-workbench` 提供瀏覽器工作台的公文 API，預設監聽 `127.0.0.1:18093`。Open WebUI 繼續驗證使用者與檔案擁有權，工作台沿用現有 EIP v12 PostgreSQL 與 Fernet 金鑰。[Rust HTTP 入口](src/main.rs) · [工作台頁面及靜態檔](../openwebui-listener/src/dashboard.rs)

## 獨立 Rust 工作台

未設定 `RUST_EIP_HOST_SOCKET` 時，`eip-workbench` 直接向原版 Open WebUI 的 `/api/v1/auths/` 驗證瀏覽器會話。設定 `COMPANY_AGENT_WEBUI_URL` 為原 WebUI 的 IPv4 loopback HTTP origin、`EIP_WEBUI_ORIGIN` 為瀏覽器 origin、`DATABASE_URL` 為 WebUI PostgreSQL。工作台使用 `EIP_DATABASE_URL`、`EIP_DB_SCHEMA` 與 `EIP_AUTOMATION_KEY_FILE` 讀寫既有 EIP v12 狀態。公開 listener 的 `RUST_EIP_WORKBENCH_BASE` 指向工作台。Open WebUI 仍負責驗證登入、模型 ACL 和儲存後端。[服務入口](src/main.rs) · [WebUI 檔案權限](src/webui.rs)

| HTTP 操作 | 獨立模式的行為 |
| --- | --- |
| `link`、`session/restore`、`automatic/pause`、`unlink` | Rust 直接向固定 Netask 位址登入，每個擁有人的 cookie 只保存在行程內，兩小時到期。使用者明確選擇保存時，服務將帳密加密並繫結本人身分。重啟後可由持久綁定重新登入。 |
| `status`、`jobs/{id}`、`documents`、`attachments` | 以目前 EIP 身分取回公文明細。瀏覽器取得綁定擁有人、時效及登入世代的附件代號。本人工作狀態及自動工作歷史來自 PostgreSQL。 |
| `process` | 支援指定 PDF、Word 或兩者的快捷指令，也支援以自然語言指定文件、經核對的行事曆 CSV、相對提醒與 EIP 預覽。Rust 重新向 EIP 驗證附件、按同一簽核公文分組並執行隔離轉檔、OCR 及模型判讀。WebUI 原儲存後端接收來源及產物，Rust 登錄固定 ID、逐檔回讀 SHA-256 與加密收條。若上傳結果不明，收條保留待人工核對。文件下載仍需 WebUI 檔案權限。 |
| `preview`、`confirm`、`/agents/calendar/{preview,confirm}` | 驗證本人 CSV 或 Agent 已驗證的帳號世代與 artifact 雜湊。以實際 Netask CSV parser 核對每列，識別來源重跑、既有寫入與可見的相同行程。本人明確確認後，在既有 PostgreSQL 共用鎖內保留寫入收條並向 Netask 寫入私人行程。清單及明細回讀成功後才標記完成。衝突或結果不明時須人工核對。 |
| `health` 與容量 | 管理員可查看清理心跳、文件名額、模型與 OCR 使用量，以及文件匣掃描器目前的模式、租約狀態、執行帳號數與成功失敗次數。文件交付模式也會回報輸出收條背景工作的狀態。該工作核對 WebUI 本機檔案登記、擁有人與內容後，才更新中斷的收條。 |

獨立文件工作需要目前瀏覽器持有人具有已啟用 `official_document_processor` 模型及其基底模型的讀取權限，WebUI 中的 `oauth.oidc.sub` 必須唯一。對已有同名 Function 的安裝，Rust 會核對啟用狀態、類型和官方 Function 內容，再讀其 valves。全新安裝可由目前啟用的 WebUI 管理員持有此模型並設定使用者或群組讀取授權，設定 `RUST_EIP_DOCUMENT_VALVES_FILE` 指到管理員或服務帳號擁有的 JSON 檔。`{}` 使用官方預設。設定檔僅在沒有同名 Function 時生效。兩種設定都由 Rust 原生執行公文工作。工作台必須取得專用 `OFFICIAL_DOCUMENT_LITELLM_API_KEY`，使用本機 LiteLLM `http://127.0.0.1:4000/v1`，並能使用 Poppler 和已設定的 PaddleOCR。Office 輸入需要已安裝的隔離 LibreOffice 映像。[文件請求](src/document_jobs.rs) · [管理員設定檔](src/document_policy.rs)

互動式工作台的預設全套輸出、需要追問的指令及期限選擇使用含宿主模式。下列背景流程由 Rust 執行公文分析、行事曆核對與寫入。獨立工作台可以保存使用者的自動處理意願，`automatic.enabled` 表示這項綁定設定。排程有無運作請查看管理員 health。

發布人員可執行 `eip-workbench --private-calendar-canary YYYY-MM-DD`，以 `EIP_CANARY_OWNER`、`EIP_CANARY_GENERATION` 與 `EIP_CANARY_ACCOUNT` 指定已授權的帳號綁定。每次重試應沿用同一個 `EIP_CANARY_ID`（UUID）、日期及來源檔。若要一併驗證正式模型政策，請用 `EIP_CANARY_SOURCE_PDF` 指定 1 MiB 以下的合成 PDF，在原文寫入一筆日期明確的行程，以及 `RUST-CALENDAR-` 接 UUID 前八個十六進位字元的測試標記。程式會讀回行程及可見對象。重跑已完成的測試時，只核對已記錄的行程。寫入結果不明時應先查收條。[私人行事曆測試](src/calendar_canary.rs)

核准清除測試行程後，可沿用原參數並加上 `--retire-canary`。程式核對收據與行程現況，只刪除相符的測試行程，再查詢當天行事曆確認已移除。

### 每小時掃描與排程交接

獨立測試部署可在 CLI 的 `[webui]` 設定 `EIP_STANDALONE_DISCOVERY = true`。正式排程仍在交付文件時，請在獨立測試資料庫執行驗收。兩種排程器共用 PostgreSQL 排程鎖，第二個程序會顯示 `standby`，直到持有者釋放租約。每次最多同時掃描 `EIP_MAX_CONCURRENT_JOBS` 個已同意的帳號，預設 4，可設 1 至 32。管理員可從 `GET /api/v1/eip/health` 查看 `workers.scheduler.mode = "discovery"`。成功次數以完成掃描的帳號計算。

每次掃描綁定擁有人及其帳號綁定版本。Rust 在登入 Netask 前、逐頁抓取和寫入結果前重新核對 WebUI 角色。角色撤銷只會暫停當次綁定版本。工作台掃描收件、簽核、通知及寄件四個文件匣，完整取得清單後才以單一交易記錄快照。工作沿用原本的擁有人加密格式和固定識別碼。新工作、掃描結果與下次執行時間，由持有排程鎖的 PostgreSQL 連線一起提交。連線中斷時，未提交的交易會回復。程序在讀取中途終止，重啟後可立即接手。掃描結束或上游回報錯誤後，於一小時後再查。掃描期間暫停或重新綁定，會阻止舊版本提交結果。

#### 登出後交付公文與行事曆

在 `[webui]` 設定 `EIP_STANDALONE_DELIVERY = true`，即可為已啟用自動處理的帳號掃描及處理公文。管理員可從 `workers.scheduler.mode = "document_delivery"` 確認模式。工作台需要專用公文模型金鑰，以及 WebUI 同一個本機 `DATA_DIR/uploads` 的寫入權限。每個帳號每輪最多選取十件新工作，手動與背景文件處理共用並行上限。

背景程序核對排程鎖、帳號授權、原檔雜湊、模型權限與計費身分，將來源檔、PDF 與可編輯 Word 登記在擁有人名下。公文有行程時，模型獨立核對原文、日期與辦理事項，驗證通過後才保存匯入用 CSV 並新增私人行程。只有工程名稱唯一吻合且成員名單核對通過，才會將行程分享至該專案。使用者若啟用 PDF 附件，工作程序會從 EIP 下載附檔，逐一比對已交付 PDF 的 SHA-256。擁有人可在工作紀錄看到結果。寫入中斷或回覆不明時會保留收條，交由人工核對。[行事曆匯入](src/calendar_automatic.rs) · [PDF 附件驗證](src/calendar_attachments.rs)

整合測試使用原版 WebUI、獨立 Redis 與有期限的瀏覽器權杖。測試在登出後核對撤銷紀錄，以全新登入下載兩份檔案，並在模型請求期間終止工作程序，驗證重啟後的計費次數。七個已同意的帳號同時到期時，測試讓四個帳號並行下載，七個帳號共取得 21 筆檔案收條。針對未帶工作階段識別碼的瀏覽器權杖，此測試為 WebUI 設定 `REDIS_URL` 與有限的 `JWT_EXPIRES_IN`。正式切換前須以正式環境的實際設定確認登出撤銷。[背景交付測試](tests/standalone_delivery.py)

#### 完整獨立執行器的設計與驗收

| 流程 | 實作狀態與驗收方式 |
| --- | --- |
| 文件匣掃描到持久佇列 | 已實作。驗證排程鎖交接、跨文件匣去重、讀取時強制終止、暫停及 WebUI 角色撤銷。新公文提交後的狀態為 `discovered`。 |
| 從佇列產生並交付文件 | 文件交付模式支援 WebUI 本機儲存。驗證檔案讀回、擁有人、撤銷模型授權及付費判讀中斷後的復原。 |
| 從公文到行事曆與使用者可見的結果 | 使用隔離測試帳號，登出後核對新增行程、專案成員、附件偏好以及下載的 PDF 內容。重送同一份公文，再模擬 EIP 已寫入但工作中斷，核對收條與最終工作通知。[行事曆整合測試](tests/standalone_calendar_delivery.py) |
| 正式環境交接 | 使用可寫入的測試 EIP 帳號與正式模型政策跑完上述流程，比對最終狀態、檔案、費用及行事曆內容。現行排程完成手上的工作後才切換。回復時由候選版釋放租約，原執行器使用相同資料庫及金鑰接手可續跑的工作。 |

獨立執行器在交接後沿用同一筆 v12 工作及擁有人。正式環境的行事曆驗收包含從 Netask 讀回行程與附件，並核對通知實際送達。整合測試使用隔離的 Netask 與模型服務。

在已安裝原版 Open WebUI 0.13.5、PostgreSQL、Redis、Poppler 和 bubblewrap 的測試環境，用該 WebUI 虛擬環境的 Python 執行 `rust_codes/crates/eip-workbench/tests/standalone_http.py`。先建置 `workflow-schema` 的 debug binary。測試啟動原版 WebUI、暫存 PostgreSQL 和隔離的 Netask、LiteLLM HTTP 模擬服務。Netask 測試位址只存在於測試程式的建置中。[真實 HTTP 契約](tests/standalone_http.py) · [日曆與可下載文件驗證](tests/standalone_operations.py)

## 含 WebUI 宿主的完整工作流程

| 正常入口 | 已接入的 Rust 工作 |
| --- | --- |
| `/api/v1/eip/link`、`unlink`、`automatic/pause`、`session/restore` | 來源及權限檢核、儲存同意、自動處理選擇、帳號綁定世代與撤銷。登入權杖、表單、RPC 回覆與登入頁解析使用 Netask Rust 程式庫。 |
| `/api/v1/eip/documents`、`attachments`、`process`、`jobs/{id}` | 已儲存帳號的 Netask 查詢、隸屬擁有人及登入世代的附件代號、分組、工作准入、加密工作、附件下載、隔離式 Office 轉檔、進度、重複送件及重啟處理。暫時登入和舊的工作保留 WebUI 宿主端會話。 |
| `/api/v1/eip/status`、`health` | 分頁查詢本人的加密自動工作及輸出、合併進行中與舊的手動工作。管理員能讀取工作健康資料。原宿主提供記憶體內會話與工作狀態。 |
| `/api/v1/eip/preview`、`confirm` | 驗證擁有人、工作來源與明確確認；CSV 解析、私人行事曆欄位、候選資料、寫入紀錄與寫入後回讀校驗。企業 Agent 行事曆另繫結工作帳號世代與檔案雜湊。 |
| Open WebUI 公文 Function、手動 EIP 工作及自動處理 | PDF 完整來源與頁碼、掃描或混合 PDF 的 PaddleOCR 分頁、模型公文欄位與原文比對、實體頁面座標、印章保留與可編輯 Word。WebUI 對話中的期限續接使用同一 PostgreSQL 加密資料、聊天擁有人、附件指紋與世代，復原後再次檢查檔案權限。 |
| 每小時自動工作 | PostgreSQL 排程鎖、容量與到期擷取、工作復原、掃描起點、每輪挑選、附件雜湊、儲存帳號世代及下載／分析階段檢查點。 |

公文分析、指令規劃及使用者期限選擇由 Rust 發送 LiteLLM Responses 請求。宿主向 Open WebUI 查詢目前使用者，Rust 核對帳號、角色及 OIDC subject 並建立 LiteLLM 用量標記。唯一服務端點是 `http://127.0.0.1:4000/v1/responses`，使用專用的 `OFFICIAL_DOCUMENT_LITELLM_API_KEY`。每個請求物件只能送出一次。只有分析請求得到明確的輸出長度截斷、未自訂上限且原上限小於 6,000 tokens 時，才能用較大上限補送一次。用量限制、上游故障、連線中斷及取消會結束呼叫。共用模型名額、已付費內容快取與使用權檢查保留在原工作流程。

聊天上傳先用檔案 ID 和目前擁有人查詢 WebUI。Rust 檢查支援的文件／圖片類型及數量，核對每個正文文號、直接附件名稱、標號和母函引據，並確認每一實體頁已歸組或明列待確認。各組判讀只取得本組以及直接關聯公文的頁面與原始行號。EIP 工作則依伺服器已選定的分組，逐項核對準備後的檔案。宿主提供 OCR 排版正規化、模型呼叫及檔案 I/O。[分組驗證](../document-workflow/src/source_groups.rs)

已儲存的 WebUI 公文訊息會從當前聊天分支重新取得附件。Rust 把已確認的檔案、Function 版本和設定寫入現有 Agent 的 PostgreSQL 工作表，在同一個交易內處理佇列容量、重送及別名。原 Python 與 Rust 可以並行提交，背景工作會再次檢查 Function 版本及檔案擁有權／雜湊。使用 `python`、`catalog` features 建置 `document-workflow`，並讓 WebUI 及其背景 worker 能讀取同一個 `RUST_EIP_DOCUMENT_LIBRARY` 或 `RUST_EIP_BIN_DIR`。[入列實作](../document-workflow/src/upload_queue.rs) · [跨版本回歸](tests/upload_queue_contract.py)

公文處理器把已核准事件所引用的原文行交給 Rust 核對「文到後七日」、「發文後兩個工作日」等期限。收文日必須來自同文號的 EIP 收文欄位。只有原文能確認期間，才會推估日期。缺少合格收文日時會標示暫用發文日。工作日僅排除週末。行事曆 CSV 也透過 Rust 套用暫排時段，保留原文明載的日期和時間，並列出待確認欄位。若行程表列出月日，Rust 只接受引用來源裡唯一且明載的排程年份。本（115）年可核對，只有「本年」則沒有可驗證年份。發文、收文、文件匣與列印時間欄位均從行程日期證據中排除。[日期與暫排規則](../document-workflow/src/dates.rs) · [日期原文核對](../document-workflow/src/source_dates.rs) · [與原流程逐筆比對](tests/dates_contract.py)

WebUI 聊天與背景工作會透過 `libdocument_workflow.so` 為已驗證的 DOC、DOCX、ODT 建立私有快照並計算雜湊，再用部署內的 `ai-gateway/eip-office:1` 離線轉成 PDF。轉換沿用原快取鍵，命中快取時也會核對輸入格式與輸出 PDF。批次以原始檔和轉檔後較大的位元組數計算上限，頁數以 Poppler 的 `pdfinfo` 驗證。JPEG、PNG、WebP 用 Rust 解碼；HEIC／HEIF 使用既有的 Pillow/libheif 取得像素。Rust 套用照片方向、白底透明度、自然檔名順序及解碼上限，並按 150 dpi 輸出不同頁面尺寸。將同目錄的 `native_photo_worker.py` 與宿主一起安裝，讓執行中的圖片解碼可隨工作取消並回收。[輸入處理](host/native_inputs.py) · [照片 PDF](../document-workflow/src/photos.rs) · [實際轉檔與取消回歸](tests/input_normalization_contract.py)

EIP 自動追蹤使用伺服器的擁有人與 EIP 身分配對設定。只有已核對的待辦工作可以產生追蹤提醒。公文已有期限時沿用原期限。未載期限時，Rust 將提醒標示為推估並保存起算依據。事前準備依已核准的行事曆列計算日期、工時與負責欄位。自動流程另以獨立模型核對準備事項，Rust 驗證核對結果引用同一事項的來源。事件合併會核對工程、起訖與提醒類別，保留每個來源段落與準備事項。辦理人必須與已核對的責任欄位一致。聊天選定單一或全部期限後，Rust 只對已驗證的日期產生提醒，重複選取會去重。要求寫入 EIP 時會產生待確認預覽。[提醒與預覽](../document-workflow/src/reminders.rs) · [責任與事件合併](../document-workflow/src/reminder_assignment.rs) · [正常入口回歸](tests/reminders_contract.py)

工作台和自動處理會先查詢本人可見的 EIP 行程。Rust 依原文日期、標題、共用對象、實際工作與多日區段篩選逐筆明細；需要模型判定時，Rust 核對模型所引文字確實出現在雙方資料，再檢查工作、工程、時間與責任證據。證據不足時保留人工核對。Rust 也依原有的筆數與輸入字數上限分批，只重用資料快照完全一致的快取；所有批次通過驗證後才提交結果。若要以已驗證的人工行程取代系統副本，Rust 會核對原始建立意圖、擁有人、可見對象與未變動的明細，下載並加密保存附件及兩份完整日曆快照，再取得一次性的刪除收條。中途取消或遠端寫入結果不明時保留原狀態，以防重送。加密紀錄沿用既有 EIP v12 資料表與金鑰，完整歷程會以位元組讀取大型加密備份。正常清理只讀建立來源與行程快照。[候選篩選](../document-workflow/src/calendar_search.rs) · [模型引用與決策](../document-workflow/src/match_review.rs) · [人工行程取代規則](../document-workflow/src/calendar_supersession.rs) · [加密歷程](../document-workflow/src/managed_events.rs)

## 宿主及外部依賴

- `host/eip_workbench_host.py` 在原 WebUI 應用存取真實帳號、具有 ACL 的檔案、暫時登入的 HTTP cookie jar 與原先保存在記憶體的附件代號。每個操作仍檢查工作擁有人和目前的身分世代。
- 原 Python 公文流程處理工作指令規則、模型分組提示、事件責任與狀態的語意審核、行程原文行的取用驗證、追蹤與準備提醒的模型提示、審核請求與結果訊息。宿主保存期限證據的型別與審核文字，並依台北時區提供今日日期。宿主依已確認擁有權的 WebUI storage handle 取得檔案，提供原本的共用內容快取與暫存目錄生命週期。
- WebUI 的共享快取、結果檔案本體的讀寫與刪除、背景檔案校驗及聊天室更新使用原宿主。Rust 管理加密 PostgreSQL 輸出收據的唯一寫入許可、已存／未寫入／結果不明狀態、刪除意向、人工核對、受租約保護的背景狀態轉換、重試與投影完成紀錄。背景工作從同一份收據重新驗證檔案，不會重新發送寫入。Rust 另提供分析復核與輸出收據管理 CLI。安裝的 Function 內容在背景工作重開時經版本比對後載入。
- 自動帳號的宿主仍執行會話維護、遠端清單查詢、審核模型回呼、遠端行事曆請求及結果通知。工作台及自動作業的外部新增先經 WebUI 目前的 Netask adapter；Rust 決定每筆新增和恢復何時可以執行，也負責受限的專案／附件編輯欄位、本人與專案成員檢核，以及回讀後的詳細資料與附件紀錄驗證。已儲存帳號也可用 Rust Netask 執行預先上傳。
- Open WebUI、PostgreSQL、EIP、LibreOffice、Poppler、PaddleOCR 及遠端模型屬執行依賴。本機契約測試只向測試服務送出資料。

## 建置與驗證

從 repo 根目錄建置兩個擴充套件和工作台。

```sh
cargo build --locked --manifest-path rust_codes/Cargo.toml --workspace --all-features
```

Listener 的 `RUST_EIP_WORKBENCH_BASE` 指到此服務。`eip-workbench` 與宿主使用相同的 `RUST_EIP_HOST_SOCKET`，由宿主建立在服務帳號專屬的 0700 目錄。宿主選用 `eip_workbench_host:create_app`，並令 `RUST_EIP_BIN_DIR` 指向 Rust 建置目錄。`libcompany_netask.so` 與 `libdocument_workflow.so` 預設從此目錄載入，也可分別設定 `RUST_EIP_NETASK_LIBRARY` 與 `RUST_EIP_DOCUMENT_LIBRARY`。選擇 Rust 計時器時設定 `RUST_EIP_SCHEDULER=1`。宿主會比對已啟用的 `official_document_processor` Function 內容，辨識原版 Function 後將新的聊天上傳導向 Rust Pipe。自訂 Function 也可明確載入本目錄提供的 Pipe，宿主路徑須能匯入 `native_document_runtime`。[Function 內容](host/official_document_processor_pipe.py)

完整回歸使用暫存 PostgreSQL、實際 loopback HTTP／Unix 連線與可解開的 Word 文件，亦以 CLI 和行程內擴充套件分別測試上傳。模型契約測試在網路隔離的 Docker 容器使用專屬的 loopback 4000，比對原版及原生 HTTP 請求、用量歸戶、重試、取消與快取。測試使用本機 `python:3.14-slim` 映像；可用 `EIP_TEST_PYTHON_IMAGE` 指向已存在且相容本機 glibc 的映像。文件欄位檢核另可使用 release 建置與 30 次交錯測量重現效能差異。[回歸入口](../../tests/regression.py) · [文件欄位量測](../document-workflow/tests/grounding_benchmark.py)

### 公文欄位檢核量測

在同一部機器，使用相同模型輸出與來源，交錯執行既有 Python 方法與 release 行程內 Rust 介面；暖機 5 輪後比較每種實作 30 次呼叫的中位時間。每次均比對回傳的公文資料完全相同。

| 來源字元數 | Python | Rust | 加速比 |
| ---: | ---: | ---: | ---: |
| 247 | 0.091 ms | 0.042 ms | 2.17 倍 |
| 10,000 | 0.890 ms | 0.127 ms | 7.01 倍 |
| 80,000 | 6.470 ms | 0.745 ms | 8.69 倍 |

這段計時包括跨語言轉換與回傳型別重建，範圍是已有 OCR 文字及模型回覆之後的公文欄位檢核。完整上傳延遲仍受模型、OCR、排隊與儲存影響。

### 獨立工作台的文件輸出

在已設定原生 EIP、直接 Open WebUI 及判讀資料庫的工作台，從簽核附件選擇器送出「只輸出 PDF」、「只輸出 Word」或「只輸出 PDF 和 Word」，會在 `POST /api/v1/eip/process` 建立工作。工作使用登入者仍可讀取的同件簽核附件分組，核對 Function 授權及唯一的 OIDC 計費身分。Rust 讀取完整 PDF 文字，掃描頁以本機 PaddleOCR 取得版面。模型判定附件關係及主公文後，程式核對發文日期、文號及主旨的逐字證據，才依選定格式輸出。Word 可編輯。模型只取得來源代碼與有行號的文字。[HTTP 工作與檔案發佈](src/document_jobs.rs) · [公文判讀及輸出](../document-workflow/src/group_analysis.rs)

規劃模型只收到本次指令，使用專用公文模型授權與登入者的計費身分。指令留空時，工作會輸出 PDF、可編輯 Word，並在公文含有已驗證行程時產生 CSV。使用已付費的規劃結果前，系統會重新核對 EIP 附件與 WebUI 模型授權。程式先彙整各組公文經獨立核對的行程，再依使用者指令計算相對提醒。若多個期限都可能符合單一提醒，結果會列出待釐清的選擇。指定 EIP 預覽時可查看目前帳號與行程比對結果，實際新增須在工作台明確確認。相同指令重送時會沿用加密規劃收據。[規劃模型設定](../document-workflow/src/instruction_plan.rs) · [手動行事曆輸出](src/document_jobs/manual_calendar.rs)

全新外部 Open WebUI 可用模型存取權管理獨立工作台。以管理員在原版 WebUI 的 `POST /api/v1/models/create` 建立 `id` 為 `official_document_processor` 的有效模型資源，`base_model_id` 設為 `null`，`params` 和 `meta` 可為空物件。用 `access_grants` 指定可使用的 WebUI 使用者或群組，例如 `[{"principal_type":"group","principal_id":"<實際群組 ID>","permission":"read"}]`。工作台用目前使用者的 WebUI 憑證讀取模型，並驗證其帳號已連到唯一 OIDC subject。

在 `eip-workbench` 服務環境設定 `RUST_EIP_DOCUMENT_VALVES_FILE=/etc/ai-gateway/document-valves.json`。檔案可只放 `{}` 以套用官方預設，或例如 `{"cloud_ocr_text_model":"gemini-3.8-flash","cloud_max_events":12}`。請使用 root 或服務帳號持有、權限 0600 的一般檔案及受保護的絕對路徑，另將專用 `OFFICIAL_DOCUMENT_LITELLM_API_KEY` 提供給該服務。新建服務時載入這兩個環境設定。工作台逐次讀取模型 ACL 和設定檔。若有同名 Function，工作台檢查其啟用狀態與已知官方腳本、讀取其 valves；新安裝可只建立模型資源並採用設定檔。[原生設定檔檢核](src/document_policy.rs) · [外部 WebUI 與 EIP 契約測試](tests/standalone_operations.py)

判讀沿用 PostgreSQL 的 `document_analysis_results` 與 `document_analysis_uses`。Rust 與舊宿主使用相同原始檔雜湊、提示詞、JSON Schema、模型設定、加密格式與資料庫鎖。每位使用者均重新核准來源權限，含快取命中。付費呼叫中斷且結果未知時，後續工作保留該收據供對帳。相容宿主的 `NativeProcessor` 也使用這個 Rust 儲存層。可重做的 OCR 快取仍使用宿主既有儲存層。[判讀收據](../document-workflow/src/analysis_registry.rs) · [新舊 worker 交叉驗證](tests/analysis_registry_contract.py) · [含掃描附件的無 Python 子程序測試](tests/group_pipeline_contract.py)

獨立文件輸出限單次模型可讀完的附件群組。自動處理可在限定次數內請模型修正內容。超限長文分段與互動式追問仍需相容宿主。已安裝的 `NativeProcessor` 會把行程候選的獨立語意覆核、來源日期與工作責任證據交給 Rust。在 `review-document-calendar` 的 `prepare`、`verify` 模式可用 JSON 重播來源及模型回答；`run` 使用操作者配置的公文模型服務憑證。[行程覆核](../document-workflow/src/semantic_review.rs) · [宿主介面](host/native_semantic_review.py) · [與原規則逐筆比對](tests/semantic_review_contract.py)
