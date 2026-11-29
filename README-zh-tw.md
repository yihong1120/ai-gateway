# AI Gateway

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

LiteLLM 模型代理、Open WebUI 整合、公司助理及公文工作流。
服務與工具依產品放在 [examples](examples/README-zh-tw.md)；公司助理核心位於 `company_agent/`，
公司共用 NAS／EIP MCP 獨立服務位於 `company_mcp/`。[Rust 工作區](rust_codes/README-zh-tw.md) 說明建置方式與各服務的相容範圍。

## 正式環境部署

正式站以 Rust 執行模型閘道、用量 API、WebUI 入口與身分整合、聊天、Agent 與公文工作器、EIP 工作台，以及 MCP 對外入口和內部授權服務。systemd 透過 Rust 部署 CLI 啟動 WebUI 服務群組。原版 Open WebUI 提供瀏覽器介面與登入工作階段，LiteLLM 和 OCR 引擎沿用現有執行環境。若需接續尚未完成的舊版 LangGraph 工作，可另外使用相容的 Python 工作器。[Rust 部署指南](rust_codes/crates/deployment-cli/README-zh-tw.md#純-rust-服務與獨立-webui) · [工作器相容範圍](rust_codes/crates/company-agent/README-zh-tw.md)

正式 MCP 須先確認後端到 EIP 的連線受到保護，才能啟用 EIP 工具。這項條件同樣適用於 Rust 與 Python 部署。[EIP 傳輸條件](docs/company-ai-codex-design.md)

## 本機安裝與啟動

Python 套件相依性統一在根目錄的 `pyproject.toml` 宣告，由 `uv.lock` 鎖定版本。CI 和 Docker 使用 uv 0.9.9。各服務可選擇自己的安裝組合。部署工具若需要 `requirements.txt`，可用 `uv export` 從同一份鎖檔產生。匯出指令與各服務的安裝組合見[開發指南](CONTRIBUTING.md#環境與依賴)。

安裝 uv 後，從 repo 根目錄建立並啟用開發環境（以下使用 Linux bash／zsh）。
再從範本建立私人設定，填入實際憑證、端點及資料庫設定；已有設定時保留原檔：

```bash
uv sync --frozen --all-extras --python 3.12
source .venv/bin/activate
cp -n config.example.toml config.local.toml
chmod 600 config.local.toml
# 填入各服務的實際設定後：
ai-gateway check
ai-gateway compose litellm up -d
```

單一私人設定為 `config.local.toml`；既有環境的一次性轉存見 [開發指南](CONTRIBUTING.md#環境設定)。
完整模型設定、原生服務及 dev profile 見 [LiteLLM 文件](examples/litellm/README-zh-tw.md)。
Open WebUI 連至 `http://127.0.0.1:4000/v1`，使用配置的受限 virtual key。
私人環境、資料庫、金鑰與預算在開發及正式環境分開管理。

## 功能入口

- [服務總覽與安裝組合](examples/README-zh-tw.md)：identity、BFF、管理、用量與部署註冊。
- [公司 AI 裝置與 CLI](examples/company_ai_access/README-zh-tw.md)：核准、交付、續期與撤銷。
- [公司助理](company_agent/README-zh-tw.md)：背景工作、工具及工作台。
- [公司資源 MCP](docs/company-ai-codex-design.md)：獨立 `company_mcp/`、Codex／Claude 原生 OAuth 及本人資源；預設停用。
- [公文工作流](examples/official_document_workflow/README-zh-tw.md)：解析、文件輸出與 EIP。
- [Open WebUI 組裝](examples/openwebui/README-zh-tw.md)：宿主入口與 Function。
- [本機推論](examples/litellm/README-zh-tw.md#本機推論)、[OCR 1.6](docs/paddleocr-vl-service.md)：GPU 服務與後端設定。
- [部署與完整驗證](examples/deployment/README-zh-tw.md)：測試、發布包及隔離資源。

開發環境安裝後，完整離線驗證與 CI 使用相同命令：

```bash
uv run --frozen --all-extras python -m examples.deployment.tools.validate
```

模型、費率及政策以 `examples/litellm/config.yaml` 為準。`docs/` 保留設計與操作文件，
實驗輸出放在已忽略的 `artifacts/`；歷史數據不代表主機目前狀態。舊 TabbyAPI、OCR 1.5／PP-OCR 備援及
已完成的模型退役工具已移除；目前只維護對應產品目錄中的啟動設定。

## AI Agent 協作流程

主協調依任務選擇專責角色，互不依賴的工作可並行，相依工作則依序交接。
需要修訂時，審核結果交回主協調安排補正。
下圖由左至右呈現多角色協作；實際工具與審核要求依伺服器設定。

```mermaid
flowchart LR
    UI["Open WebUI<br/>身分與任務"] -->|授權與佇列排程| C["主協調 Agent<br/>規劃與按需委派"]

    subgraph Specialists["專責 Agents"]
        K["知識 Agent<br/>附件／NAS／MCP"]
        E["EIP Agent<br/>公文與行事曆"]
        S["研究 Agent<br/>搜尋與來源引用"]
        D["文件 Agent<br/>Word／PPT 修訂"]
        A["資料 Agent<br/>Excel 統計圖表"]
        G["工程圖 Agent<br/>CAD／2D 草稿"]
    end

    C --> K
    C --> E
    C --> S
    C --> D
    C --> A
    C --> G
    K --> M["主協調整合<br/>來源與交付驗收"]
    E --> M
    S --> M
    D --> M
    A --> M
    G --> M

    M -->|需獨立校核| R["審核 Agent<br/>唯讀校核成果"]
    R -.->|需修訂| M
    R -->|通過| O["回覆與私人下載<br/>待確認操作"]
    M -->|無需校核| O

    classDef entry fill:#eef2ff,stroke:#6366a0,color:#1f2937
    classDef agent fill:#edf8f0,stroke:#4b8b62,color:#1f2937
    classDef review fill:#fff5df,stroke:#b58a31,color:#1f2937
    class UI,O entry
    class C,K,E,S,D,A,G,M agent
    class R review
    style Specialists fill:#f8fafc,stroke:#b8c5d6,color:#334155
```

各角色透過 LiteLLM 使用固定配置的模型；PostgreSQL 保存佇列、checkpoint 與成果紀錄。
Agent 審核只核對內容，受控存檔與行事曆寫入仍需本人在工作台預覽確認。
角色分工與設定見[公司助理](company_agent/README-zh-tw.md)。

## 架構與執行契約

各應用程式管理自己的資源，並透過 PostgreSQL lease 管理背景工作。Rust 公司助理可為同一帳號同時執行兩筆獨立的具名檔案讀取。可能變更資料的工作仍按該帳號的送出順序執行。
工作重啟不重播外部操作；已完成成果、待確認與結果不明分開保存。
並行名額、資料一致性及取消處理見 [架構說明](docs/runtime-refactor.md)，
各產品設定與操作限制見上方功能文件。
