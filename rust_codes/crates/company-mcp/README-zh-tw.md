# Company MCP

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

這個 Rust 程序提供 `/company-mcp` 的 MCP Streamable HTTP 入口、受保護資源的 OAuth metadata、`/healthz` 和 `/readyz`。它使用官方 Rust SDK 與目前 Python 服務的 16 個工具 schema。程序只監聽 loopback。服務使用既有 `COMPANY_MCP_ENABLED`、`COMPANY_MCP_ORIGIN`、`COMPANY_MCP_ISSUER`、`COMPANY_MCP_CLIENTS`、`COMPANY_MCP_ALLOWED_CIDRS`、`COMPANY_MCP_BACKEND_KEY`、`COMPANY_MCP_PORT` 及 `COMPANY_MCP_BACKEND_URL` 環境變數。

在原有 WebUI 私有資源後端運行的主機，載入上述環境設定後執行 `cargo run -p company-mcp`。HTTP 邊界使用實際 TCP peer 位址、設定的 Host 與 Origin。部署反向代理負責其前方的來源網段過濾，並將公開 Host 傳給入口。

每次呼叫帶著該請求的本人 bearer assertion，另以專用服務金鑰向同機 `/internal/company-mcp` 驗證。工具結果交回前會重新查驗身分、授權、資源版本並記錄稽核。後端負責 JWT、即時 OIDC introspection、本人 grants、NAS／EIP 綁定、存放操作／成果及瀏覽器確認。

`catalog.json` 由既有 `company_mcp.tools.TOOLS`、`contract_digest()` 使用鎖定版本的 Pydantic 及 MCP 套件匯出；readiness 會比對工具摘要、issuer、resource、clients、protocol。工具 schema 修改時應一併更新並驗證此檔案。

## 私有授權服務

同一個 Rust 程式以 `cargo run -p company-mcp -- authority` 啟動私有 `POST /internal/company-mcp`，預設在 `127.0.0.1:18092`。公開 MCP 程序的 `COMPANY_MCP_BACKEND_URL` 可改為 `http://127.0.0.1:18092/internal/company-mcp`。私有服務以 `COMPANY_MCP_RESOURCE_ADAPTER_URL` 指向既有 WebUI 資源處理端，預設 `http://127.0.0.1:8080/internal/company-mcp`。

私有程序需要 WebUI 的 PostgreSQL `DATABASE_URL`、`COMPANY_AGENT_DATABASE_URL`、EIP 資料庫設定、`OPENID_PROVIDER_URL`、`COMPANY_MCP_INTROSPECTION_CLIENT` 與 `COMPANY_MCP_INTROSPECTION_SECRET`。可透過 `COMPANY_MCP_AUTHORITY_PORT` 設定私有埠。Rust 查核 RS256、issuer、resource audience、允許的 OAuth client、五分鐘效期、scope 及 Keycloak 線上 session，並查出唯一啟用且綁定該 subject 的 WebUI 帳號。現有 grant 期限、撤回與 revision、工具速率限制、稽核、工作快照、產出歸屬與 SHA 校驗直接讀寫原有 PostgreSQL 資料。

`workspace_prepare`、`artifact_get` 在 Rust 執行。公文分析的準備、本人確認、查詢與授權管理也在 Rust 執行。

將 `/agents/mcp`、`/agents/mcp/app.js`、`/agents/mcp/status`、`/agents/mcp/access` 及 `/agents/mcp/operations/{id}` 與其 `/start` 導向私有程序，即可使用上述瀏覽器功能。`COMPANY_AGENT_WEBUI_URL` 應指向原有 WebUI 主機，以驗證瀏覽器 session。公文操作依既有 `COMPANY_MCP_EIP_TRANSPORT_ACKNOWLEDGED`、來源 handle 與目前 EIP 綁定版本進行檢查。`document_analysis_prepare` 保存待確認操作，本人同站確認後將工作加入既有 `mcp_analysis` 佇列。`operation_status` 讀取相同 PostgreSQL 工作資料，既有 worker 負責實際公文分析。

NAS 查詢與分頁閱讀使用 DATA_DIR/company_agent/nas.key、Synology HTTPS 端點及本人帳號。company-netask 使用既有的 Fernet 金鑰、擁有人與綁定版本，向 Netask 查詢公文、附件、行事曆及詳情。calendar_plan_prepare 產生待人工確認的私人 CSV。eip_read_attachment 使用已下載 PDF 快照及分頁收條，使用者可要求單頁 OCR。PDF 文字採 Poppler，輸出順序與 PyMuPDF 可能有差異。PDF 和 NAS Office 解析子程序需要 Linux 的 bubblewrap、prlimit 與 Poppler。DOC／DOCX 公文轉成 PDF 時使用既有隔離 LibreOffice 映像。readiness 可辨識 Rust 混合排程器的 PostgreSQL lease，核對啟用的 issuer、resource、clients 及工具摘要。使用原排程器的部署會向原處理端核對同一契約。16 項 MCP 工具的授權、執行與結果複驗在 Rust 私有服務內進行。本人確認的付費公文分析由工作佇列背景執行。要執行使用真實 PostgreSQL 與簽章測試 token 的回歸測試，從 repo 執行 `rust_codes/crates/company-agent/tests/postgres-contract.sh`。

使用 `ai-gateway native run --rust-only` 並啟動 `worker`、`mcp-authority` 和 `mcp` 後，Rust worker 可執行本人確認的付費分析。請在 WebUI 設定 `COMPANY_MCP_EIP_TRANSPORT_ACKNOWLEDGED=true`，並啟用 `official_document_processor` 或提供管理者控管的 `RUST_EIP_DOCUMENT_VALVES_FILE`。worker 使用 PostgreSQL、現有 EIP 金鑰與個人模型端點，依使用者的設定檔規劃、判讀附件及核對期限。PDF、Word 和行事曆 CSV 交付給本人，寫入 EIP 仍需另行預覽確認。

沒有相符的 worker 租約時，`/readyz` 與新操作的確認會回覆 503。同一項操作再次確認會取得原有工作 ID。隔離測試使用本機的 EIP 和模型替身，檢查計費身分、附件更換、授權撤銷、限流與取消。[背景工作測試](../company-agent/tests/native_mcp_analysis.py)
