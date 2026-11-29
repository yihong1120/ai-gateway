# Gemma 4 本機推論

## 正式 LiteLLM 的 128K 服務

工作站 A 使用 RTX 4090，與正式攝影辨識及 PaddleOCR 共用 GPU。LiteLLM 的模型名稱為 `gemma-4-12b`。單次請求的訊息、工具定義、對話模板及輸出合計最多 131,072 tokens。預設輸出預算為 4,096 tokens，接近輸入上限時請明確設較小的 `max_tokens`，為模型回覆留出空間。

vLLM 0.31.0 使用 Google Gemma 4 12B IT QAT W4A16 權重、FP8 KV cache 與 eager 模式。為保留共用 GPU 的餘裕，服務一次處理一個序列，其他請求排隊。啟用分塊 prefill，每批最多 1,024 tokens，KV cache 固定為 1.75 GiB（`kv-cache-memory-bytes: 1879048192`），`gpu-memory-utilization` 為 0.46。本機 Compose profile 為 `local-model`，文字後端綁定 `127.0.0.1:5003`。用戶端沿用 LiteLLM API 與既有的個人金鑰。

2026-11-28 經正式 LiteLLM 驗收，使用 131,040 個輸入 tokens 並預留 32 個輸出 tokens 的請求成功。本機 Gemma 正確回傳位於開頭、中段及結尾的三組識別碼，實際輸出 18 tokens，首個輸出約 48.8 秒，整筆約 49.2 秒。131,073 個輸入 tokens 的請求回傳 HTTP 400。中文短問答及自動工具呼叫也通過。這次長請求期間，合成單頁 OCR 辨識耗時 0.23 秒，攝影辨識持續傳輸，GPU 可用顯存取樣最低為 2,099 MiB。

## 部署沿革

本頁保留 Gemma 部署與相容命名的背景，通用啟動方式統一見
[LiteLLM 本機推論](../examples/litellm/README-zh-tw.md#本機推論)。
目前的來源入口為根目錄 `docker-compose.yml` 的 `local-model` profile，
使用 `ai-gateway compose local-model up -d`；後端參數使用私人
`vllm.local.yaml`；不再以 `gemma4/` 目錄及模型專屬環境變數承接部署。

既有 Open WebUI／LiteLLM 公開模型 alias `gemma-4-12b` 與上游 ID
`gemma-4-12B-it-exl3-4.00bpw_mul1` 保持相容。上游名稱含有 EXL3 並不表示
實際權重或推論軟體；後端實際使用的模型與 parser 由該次原生 YAML 決定。

2026-10-14 的 vLLM 0.31.0／Gemma QAT W4A16 遷移、工具呼叫、256K 上下文及並發限制見
[vLLM 遷移報告](gemma4-vllm-migration-2026-10-14.md)與
[聚合結果](gemma4-vllm-migration-results.json)。重新量測容量使用
[目前診斷工具](../examples/deployment/diagnostics/README-zh-tw.md)，另存 workload 與執行結果。
這些證據記錄測試當時的參數與主機，不代表通用範本對其他模型的容量保證。

既有主機的 Nginx、systemd、來源 ACL 與網路入口需另外核對；本次來源整理不會
替換它們、重啟容器或變更 gateway 金鑰權限。更新與回復使用該主機保存的部署收條與設定。

通用 Nginx／systemd 範本及預設 loopback 限制見上述本機推論文件。
切換時須更新既有 unit 的設定路徑，不再引用舊 `infra/` 來源。
