# 啟動 Rust 服務

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

`ai-gateway native` 讀取同一份 `config.local.toml`，使用與 CLI 同目錄的執行檔。可用 `native --bin-dir <目錄>` 指定另一個建置目錄。下列指令在 repo 根目錄執行。

```sh
cargo build --locked --release --workspace --all-features --manifest-path rust_codes/Cargo.toml
rust_codes/target/release/ai-gateway --config /etc/ai-gateway/config.local.toml native run --company-ai-bridge listener gateway
```

在既有 `[webui]` 設定 `WEBUI_PORT` 為瀏覽器入口，以及 `RUST_WEBUI_HOST_PORT` 為原始 Open WebUI 的獨立 loopback 連接埠，例如 8080 與 28080。該宿主繼續提供 WebUI session 查詢。`DATABASE_URL` 必須指向它使用的 PostgreSQL。`[company_ai_access]` 沿用既有 registry、LiteLLM、網段、Keycloak 及金鑰設定，並設定至少 32 個可列印 ASCII 字元的 `AI_ACCESS_BRIDGE_KEY`。啟動器將這把共用金鑰投影到 listener 和 gateway。若兩個設定區段都有這把金鑰，值必須一致。公網入口由現有反向代理提供。[Gateway 服務與測試](../model-gateway/README-zh-tw.md)

若同一台主機的反向代理在每個請求的 `X-Forwarded-For` 右側加入實際連線的 client IP，指定代理的 loopback 位址。

```sh
rust_codes/target/release/ai-gateway --config /etc/ai-gateway/config.local.toml native run --company-ai-bridge --ai-proxy-peer 127.0.0.1 listener gateway
```

同組選取 `gateway` 時 listener 會連到它的 `RUST_MODEL_GATEWAY_LISTEN`，預設為 `127.0.0.1:18013`。單獨啟動 listener 時可用 `[webui].AI_ACCESS_BRIDGE_URL` 指定獨立執行中的服務。原設定的 `[webui].AI_ACCESS_ENABLED=true` 也能啟用橋接。未指定代理時，listener 使用自己看到的 TCP peer。佈署應僅讓指定的可信代理連入使用轉送標頭的 socket。

## 服務和資料庫

| 指令的服務名稱 | TOML 區段 | 預設埠 |
| --- | --- | --- |
| listener、host（外部 Open WebUI） | webui | 8080、28080 |
| gateway | company_ai_access | 18013 |
| identity、chat | webui | 18083、18082 |
| agent、worker、eip | webui | 18091、18094（worker 即時計數）、18093 |
| management、usage | identity、ai_usage | 18005、18012 |
| mcp、mcp-authority | company_mcp、webui | 18090、18092 |

選取多個服務時啟動器將對應的 listener、BFF 和服務位址連起來。例如 `native run listener identity chat agent` 會將 Visionnaire chat 連到私有 socket，預設該入口為 28082。安裝時可使用 `COMPANY_AGENT_VISIONNAIRE_PORT` 修改。單服務啟動會以該程序取代 CLI，適合使用各自 Unix 帳號的 systemd 服務。群組模式使用啟動帳號，一個子程序離開便結束整組，收到 SIGTERM 或 SIGINT 時給予最多 20 秒清理後回收子程序。

Agent 和公文服務沿用 WebUI 設定中的工作資料庫、私有目錄和既有金鑰。有分開的資料庫時，設定 `COMPANY_AGENT_DATABASE_URL` 和 `EIP_DATABASE_URL`。檢查及套用資料表由 `workflow-schema` 執行。`setup --apply` 會升級 schema 並在全新、空的資料集建立金鑰，重複執行保留既有金鑰。已有加密資料的安裝需提供對應的原金鑰。

```sh
rust_codes/target/release/ai-gateway --config /etc/ai-gateway/config.local.toml native setup agent eip
rust_codes/target/release/ai-gateway --config /etc/ai-gateway/config.local.toml native setup --apply agent eip
```

worker 預設亦能派送現有 v31 相容工作；在 repo 工作目錄執行並將 `COMPANY_AGENT_GRAPH_PYTHON` 指向已安裝 host 套件的 Python。執行 `native run --native-only-worker worker` 時只領取原生可處理工作。要啟用宿主 callback，在 chat 和原 WebUI 宿主設同一 `RUST_AGENT_PIPE_SOCKET`。公文宿主與 eip 使用 `RUST_EIP_HOST_SOCKET`。worker 的 WebUI 通知可設定 `RUST_AGENT_WEBUI_EVENT_SOCKET` 或沿用 EIP socket。各 socket 路徑位於工作帳號持有的私有目錄。宿主、LiteLLM、Keycloak 及 PostgreSQL 由原部署提供。[Agent 執行模式](../company-agent/README-zh-tw.md)

### 一組啟動聊天與公文工作台

在 repo 根目錄執行下列指令。將下方設定併入原有的 `[webui]`，保留原資料目錄、資料庫、WebUI session 簽章金鑰及模型設定。路徑需改成安裝環境的實際值。socket 的上層目錄應由服務帳號持有且權限為 0700。

```toml
[webui]
RUST_WEBUI_PYTHON = "/opt/webui/bin/python"
RUST_WEBUI_HOST_PORT = 28080
RUST_EIP_HOST_SOCKET = "/run/ai-gateway/eip.sock"
RUST_AGENT_PIPE_SOCKET = "/run/ai-gateway/agent-pipe.sock"
RUST_WEBUI_USAGE_FUNCTIONS = "1"
```

```sh
rust_codes/target/release/ai-gateway --config /etc/ai-gateway/config.local.toml native run host listener chat worker eip
```

`host` 透過原 Open WebUI 使用的 Python 執行檔提供單一 loopback 宿主。它會載入 Rust 公文、行事曆與聊天室的介面，使用已有的 session 簽章金鑰及資料目錄。同時選擇 `worker` 時只由獨立 worker 持有派工鎖。同組的混合 worker 預設使用 `RUST_WEBUI_PYTHON`；可用 `COMPANY_AGENT_GRAPH_PYTHON` 指定另一個能執行 v31 工作的環境。將專案安裝在其他位置時，可用 `RUST_WEBUI_ADAPTER_DIR` 指定包含 `serve_host.py` 的目錄。已獨立佈署宿主時，在原 WebUI launcher 設定相同的 socket 和 factory 即可。

### 純 Rust 服務與獨立 WebUI

先以原部署提供的 PostgreSQL、Redis、Keycloak、LiteLLM 和獨立 Open WebUI 運作。原版 WebUI 只對內監聽，例如 `127.0.0.1:28080`，在 CLI 的 `[webui]` 設定 `RUST_WEBUI_HOST_PORT = 28080`。啟動一般聊天前，設定 Rust chat 的模型連線及 WebUI 端模型授權。[WebUI 連線與 headers](../visionnaire-chat/README-zh-tw.md#原版-open-webui-的-rust-模型連線)

```sh
cargo build --locked --workspace --no-default-features --release --manifest-path rust_codes/Cargo.toml
rust_codes/target/release/ai-gateway --config /etc/ai-gateway/config.local.toml \
  native run --rust-only --company-ai-bridge listener gateway identity chat agent worker eip management usage mcp mcp-authority
```

這個命令啟動 11 個 Rust 程序。CLI 從子程序環境移除本 repo 的 Python 宿主和舊工作執行器的 socket 設定。worker 只領取有原生實作的工作。MCP 的付費分析需對應執行器取得專屬的就緒鎖，服務才會接單。

若要從原版 WebUI 處理上傳公文與後續期限提醒選擇，在 `[webui]` 配置 `RUST_EIP_DOCUMENT_VALVES_FILE`（公文處理設定檔）與 `OFFICIAL_DOCUMENT_LITELLM_API_KEY`，並在 WebUI 授予使用者公文模型權限。[公文工作台設定](../eip-workbench/README-zh-tw.md)

## 本機回歸測試

測試會建立本機暫存 PostgreSQL，啟動 Rust gateway 與 listener，檢查反向代理和直接連線、session 與 OIDC subject、SSE、schema、金鑰和整組停機。需要 PostgreSQL 的 `pg_config` 與 `initdb`。

```sh
cargo test --locked --manifest-path rust_codes/Cargo.toml -p deployment-cli
cargo build --locked --manifest-path rust_codes/Cargo.toml -p deployment-cli -p workflow-schema -p openwebui-listener -p model-gateway
PYTHONDONTWRITEBYTECODE=1 uv run --frozen --isolated --no-dev --python 3.11 --extra identity-services python rust_codes/crates/openwebui-listener/tests/company_ai_bridge.py rust_codes/target/debug/openwebui-listener rust_codes/target/debug/ai-gateway
```

原 WebUI 宿主及 `chat` 同時設定 `RUST_WEBUI_USAGE_FUNCTIONS=1` 與共用的 `RUST_AGENT_PIPE_SOCKET` 可啟用 Rust 的「我的今日額度」與 Keycloak 計費 Filter。啟動器會提供該 WebUI 專屬的唯讀用量金鑰給此功能。[身分與額度設定](../visionnaire-chat/README-zh-tw.md#每日用量-pipe-與預算-filter)


### 一起啟動全部服務

服務的 TOML 區段及外部 PostgreSQL、Redis、LiteLLM、Keycloak 設定完整後，可用同一個 CLI 啟動 11 個 Rust 服務程序及 Open WebUI 宿主。瀏覽器公開來源由 `[webui].WEBUI_URL` 設定，身分管理與 WebUI 可使用不同資料庫。

```sh
rust_codes/target/release/ai-gateway --config /etc/ai-gateway/config.local.toml native run --company-ai-bridge host listener gateway identity chat agent worker eip management usage mcp mcp-authority
```

一般混合 worker 以程序專用的暫時金鑰載入 WebUI ORM。僅在啟用 Function valves 加密或設定外部 MCP 伺服器時，它才使用原宿主的 `WEBUI_SECRET_KEY` 或工作目錄的 `.webui_secret_key`。外部 MCP 伺服器使用該帳號現有的 OAuth 設定。MCP 分析工作只接收公開的 client、issuer 與網路政策。私有 authority 持有 introspection 與 backend 金鑰。

整組回歸從瀏覽器入口驗證真實的登入及工作台 session，確認匿名請求無法讀取本人資料，再向模型 gateway、工作派送、OIDC、管理、用量以及公開與私有 MCP 的實際介面檢查回應。測試使用臨時資料庫與隔離網路。[整組啟動測試](../../tests/composed_host.py)

## 獨立 DEV 測試站

DEV 入口讀取既有 setup 在服務帳號家目錄建立的 `~/.config/ai-gateway-dev/{webui,ai-access,litellm}.json` 和 `company.json`。在 repo 根目錄完成上方 release workspace 建置後，可先逐項檢查。WebUI 檢查也會用該站的 Python 實際載入三個 Rust 擴充模組。

`native dev webui` 使用混合宿主與 `--all-features` 建置。該 DEV 站在 OIDC 回呼建立帳號與 session 前執行 `dev_roles` 檢查，並載入原有的公文、助理與用量 Function。測試獨立 Rust 服務時請使用上方的 `native run --rust-only` 設定。

```sh
rust_codes/target/release/ai-gateway native dev webui --check
rust_codes/target/release/ai-gateway native dev ai-access --check
rust_codes/target/release/ai-gateway native dev litellm --check
```

要在已完成原 DEV setup 的主機執行，移除對應命令的 `--check`。每個命令在前景執行，需要空出原 DEV 單元使用的埠。WebUI 的公開 loopback 入口為 18082，原生 listener 轉送至 28084 的 DEV 宿主。AI access 位於 18083 並連線至 14002 的 DEV LiteLLM。指定 `native dev relay` 可啟動原拓樸所用的 Tailscale TCP relay，沿用單一允許來源 IP。

啟動器驗證 DEV 專用 PostgreSQL 帳號、埠、資料庫、schema、來源、資料目錄與 OIDC 設定。WebUI OAuth manager 驗證 provider 後，由 Rust 解析 `dev_roles` 並決定 `dev-user` 或 `dev-admin` 的站內角色。DEV 對共用 Keycloak 帳號管理路徑回覆 403，並在 HTTP 回應標記 `X-AI-Environment: dev`。宿主沿用既有 DEV 加密金鑰檢查及帳號連線公告。部署環境預先使用原 DEV setup 配置 Keycloak、建立 schema、安裝第三方 WebUI／LiteLLM 與產生私密快照。

隔離測試建立臨時 PostgreSQL，實際啟動 DEV WebUI、listener 與模型 gateway，並以合成 IdP 資料覆蓋已安裝的 OAuth callback。[DEV 啟動測試](tests/dev_site.py)

## 發行原始碼套件

既有安裝工具以 ZIP、manifest 與 SHA-256 辨認發行版本。Rust 可以產生相同格式的 Company AI 與身分／BFF 套件。BFF 也支援驗證 Python 產生的舊版本，並在暫存目錄內解包後，按雜湊發布至指定版本目錄。再次安裝相同版本時會逐檔檢查。套件內容沿用原來供 Python 服務安裝的來源清單；Rust 服務的執行檔由 Cargo release 建置產生。

```sh
rust_codes/target/release/ai-gateway identity-bundle build /tmp/identity-build
rust_codes/target/release/ai-gateway identity-bundle verify /tmp/identity-build
rust_codes/target/release/ai-gateway identity-bundle stage /tmp/identity-build /tmp/identity-versions
rust_codes/target/release/ai-gateway company-ai-release --version 1.1.3 --portal https://ai-dev.changdar-server.mooo.com --output /tmp/company-ai-1.1.3.zip
```

身分套件測試將本機原始碼的 170 個成員、整份 ZIP 及 manifest 逐位元組比對，再以兩個實作驗證同一個版本目錄。Company AI 發行測試涵蓋三個既有 portal、ZIP 位元組、檔案清單及重複發布。[跨版本發行回歸](tests/identity_bundle.py)

## 正式升級的離線檢查

`ai-gateway production-upgrade stage` 讀取發行端另外提供的 SHA-256、封存包與既有 nginx 設定，在新目錄解包並產生獨立的 nginx 候選檔。它核對來源版本、正式 portal、manifest、每一個檔案與簽署檢查收條，再沿用原下載路徑的存取限制。`verify-smoke` 可重新檢查已有的正式驗收 JSON。測試以合成套件逐一移除原驗收項目，驗證 22 個必要檢查與已撤銷的測試金鑰。[升級套件與收條測試](tests/production_upgrade_contract.py)

```sh
rust_codes/target/release/ai-gateway production-upgrade stage --help
rust_codes/target/release/ai-gateway production-upgrade verify-smoke --help
```

Antigravity 版本須附帶每支 Windows PowerShell 腳本及安裝程式的 Linux 簽章驗證記錄。nginx 會複製既有 `Get-CompanyAIKey.ps1` 的規則，兩個輸出路徑都必須是新名稱。

```sh
rust_codes/target/release/ai-gateway production-upgrade stage \
  --archive source-release.zip --sha256 "$SOURCE_SHA256" --source-version "$SOURCE_VERSION" \
  --output staging/release --nginx-input current-company-ai-production.conf \
  --nginx-output staging/company-ai-production.candidate.conf
```

驗收人員可將正式 smoke 產生的回執帶回離線工作目錄，驗證公開 BFF 流程、一次模型呼叫、測試裝置撤銷與 key 清除，以及該版本必需的 Windows 下載項目。回執本身由執行驗收的人員提供，這個命令核對其內容。可用同一份封存包及 SHA-256 重現檢查。[安裝包與回執測試](tests/production_upgrade_contract.py)

```sh
rust_codes/target/release/ai-gateway production-upgrade verify-smoke \
  --archive source-release.zip --sha256 "$SOURCE_SHA256" --source-version "$SOURCE_VERSION" \
  --receipt production-validation.json
```

### 既有正式站的服務切換與回復

`production-upgrade apply` 僅允許 root 在既有的 `changdar02-System-Product-Name` 主機執行。它要求已有執行中的 Company AI 服務、私密設定、PostgreSQL 登錄資料庫與原加密金鑰，並取得該站的升級鎖。可用下列指令查看封存包、獨立 SHA-256、已核准 Codex 版本與 smoke 程式的參數。

```sh
rust_codes/target/release/ai-gateway production-upgrade apply --help
```

升級器以現有服務帳號驗證候選應用程式，在服務停止後備份 registry 目錄、金鑰與該 PostgreSQL schema 的 custom-format pg_dump，再切換設定、systemd 及 nginx。服務恢復健康後，既有 Python smoke 會經公開 BFF 執行一次計費模型呼叫，驗證拋棄式裝置已撤銷，並核對金鑰和對應版本的下載項目。工作紀錄保存在 `/var/backups/company-ai-access/<UTC 時間>` 的私密目錄。失敗回復會還原三個部署檔及原服務，保留資料庫中最新的裝置撤銷紀錄。本次測試使用暫存目錄與替代命令執行器。[成功與回復測試](src/production_upgrade/live/tests.rs)

### 啟動前核對已切換的資料庫

部署使用檔案同步與 PostgreSQL 切換收據時，可在 systemd 的 `ExecStartPre` 執行 `ai-gateway --config <private-config> native verify-promotion --receipts <cutover-directory> --database <database> --owner <role>`。指令核對檔案同步雜湊、唯一的資料庫切換記錄，以及實際連線資料庫的名稱、擁有人、OID 和寫入模式。核對過程只讀取檔案與資料庫。
