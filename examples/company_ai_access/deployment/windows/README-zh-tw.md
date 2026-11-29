# Company AI 內部程式碼簽署

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

主機 B 管理專供程式碼簽署的私有根憑證授權單位（CA），並發布公開憑證撤銷清單（CRL）。CHANGDAR 是 Windows 11 虛擬機器，橋接 IP 為 192.168.1.98。其電腦簽署金鑰不可匯出，正式腳本在這台機器上以 Windows Authenticode 簽署及驗證。舊版員工 PS1 不會安裝信任憑證。changdar-ai 的 EXE 在使用者透過介面明確同意後，才會將信任憑證設於 CurrentUser 範圍，毋須系統管理員權限或變更整台電腦的設定。

## changdar-ai EXE

主要下載位置為 `/company-ai/downloads/changdar-ai-setup.exe`。政策新增 `product_name: changdar-ai` 與 `windows_installer_url`，原有 PS1 網址仍供 IT 使用。Flutter 串接指引位於 `docs/company-ai-access-flutter-handoff.md`。

這個 AnyCPU .NET Framework 4.8 WinForms 執行檔內含已簽署的腳本、公開根憑證與發行者憑證，以及雜湊清單。Windows 11 已內建執行階段。Windows ARM64 需要 .NET Framework 4.8.1，並須另外完成實機驗收。EXE 使用 asInvoker，拒絕以提高的權限進行互動式安裝，使裝置註冊、DPAPI 與設定都屬於員工帳號。更新產品及提供者的顯示名稱時，會保留原有的 CompanyAI 資料目錄和提供者 ID。

使用者勾選信任並按下開始後，安裝程式會核對資源雜湊及指定的公開憑證，建立以個人 ACL 保護的解壓縮目錄，先將指定的根憑證加入 CurrentUser。安裝程式在線上驗證憑證鏈與撤銷狀態，並使用 WinVerifyTrust 驗證自身 PE 及每個 PS1，通過後才新增發行者。驗證失敗會移除本次新增的信任項目。接著以僅限本次程序的 RemoteSigned 政策執行安裝，以相容原廠安裝程式。安裝不會變更 CurrentUser／LocalMachine 的永久執行政策，強制套用的 GPO 優先。公司簽署的認證輔助程式以僅限本次程序的 AllSigned 執行，因此使用 Windows 預設 Restricted 政策的新帳號也能在安裝後驗證身分。

介面預設勾選 Claude Code 與 Codex。員工也可以選 Google Antigravity Windows 版（2.15 以上），單獨安裝或搭配任一工具。安裝後可用 `antigravity` 啟動。介面即時顯示安裝輸出，預設不勾選取代提供者，並要求使用者依既有流程在瀏覽器明確核准並比對代碼。同意前可查看憑證指紋。內部 CA 簽署後，SmartScreen 仍可能因信譽不足或初次辨識不到發行者而顯示提示。

1.4.0 起的安裝程式須使用四個已審查且具 Authenticode 簽章的腳本，包含 `Start-CompanyAntigravity.ps1`。以該簽署封存檔建置 EXE，再於既有 Windows 簽署虛擬機器上簽署 EXE，兩者一併發布。使用卸除式媒體時，`Sign-ChangdarAIInstaller.ps1 -LocalOutputOnly` 會在輸入檔旁寫出已簽署的 ZIP 與驗證報告，供帶回建置主機。舊版三腳本封存檔仍可與該版本已審查的來源核對，搭配其原始安裝程式還原。

1.2.4 會取得第 2 版 Codex 目錄，並將下載的模型清單與安裝時記錄的清單核對。已註冊兩種用戶端的員工，可在一般 Windows PowerShell 執行已簽署的 `Setup-CompanyAI.ps1 -Tools Both -RefreshModelsOnly`，更新兩個選單。1.2.3 安裝程式仍會取得原來只有三筆的 Codex 目錄。

1.2.3 修正受信任的家目錄或專案設定覆寫受管理預設值的問題。Windows 的 `codex` 入口是小型 CMD 啟動器，會先呼叫公司簽署的 PowerShell 啟動器，再執行固定版本的原生 Codex 執行檔。每次執行都會選取受管理的家目錄，並在使用者的參數前傳入模型、提供者、目錄與常駐程序的預設值。三個核准的 Gemini 模型中會保留先前儲存的選擇，使用者仍可明確傳入 `-m`。個人設定不受影響。安裝程式尋找工具時會略過自己的 CMD 入口，避免遞迴安裝。既有裝置可使用 `-Tools Codex -RefreshModelsOnly` 升級已簽署的啟動器，不必再次從瀏覽器核准。受管理指令目錄會移到使用者與目前程序 PATH 的最前面，並保留其他項目，也能修正舊安裝中原生執行檔排在啟動器前面的狀況。

1.2.1 為下載、讀取、輪詢的暫時性失敗加入有次數上限的重試，另提供僅含公開資訊的進度檔、核准碼／倒數／連結按鈕、可據以處理的錯誤分類、重新執行與安全取消。金鑰送達後會完成設定及 ACK，不會強制終止程序。每個帳號使用互斥鎖以防重複啟動 EXE。每次核准都需使用者同意，重試有上限。瀏覽器核准碼有效十分鐘，成功核准後另有五分鐘的啟用期限，即使下一次原生用戶端輪詢時核准碼剛過期也適用。

`--ui-self-test REPORT.json` 會測試倒數、連結驗證與所有錯誤分類，過程不註冊裝置、變更信任設定或呼叫模型。`tests/windows/Test-ChangdarAIRecovery.ps1` 透過注入故障驗證暫時性錯誤恢復、重試上限、永久 HTTP 拒絕、取消，以及已遮蔽機密資訊的狀態輸出。

使用已另行審查並在 Windows 簽署的腳本 ZIP 建置。

```bash
python examples/company_ai_access/deployment/windows/changdar-ai/build.py --signed-scripts SIGNED_SCRIPTS.zip --sha256 VM_REPORTED_SHA256 --output NEW_OUTPUT_DIRECTORY
```

只將已核對雜湊的簽署輸入 ZIP 交給簽署虛擬機器，在該機器執行 `Sign-ChangdarAIInstaller.ps1`，比對傳回的產物雜湊，再獨立以 Linux 驗證。`signed_release.py` 接受 `--source-version`、`--windows-version`、`--installer`、`--unsigned-installer` 及獨立記錄的雜湊值。它只允許 PE 的校驗和、憑證目錄變動及在檔尾新增的 Authenticode 憑證。已審查的腳本內容必須完全一致。封裝發布前，四個檔案都要通過簽章、時間戳記、CRL 與指定根／終端憑證的驗證。

`--self-test REPORT.json` 會核對資源雜湊與 Windows 簽章，不變更信任設定、不安裝工具也不註冊裝置。簽署虛擬機器已通過此測試、由檔案總管正常啟動 GUI，以及直接呼叫相同 CurrentUser 信任設定程序的測試。員工透過 GUI 安裝完整 CLI 與 ARM64 另需驗收。此虛擬機器為執行原生簽署，已預先在電腦層級安裝簽署信任憑證。

先前正式版 1.1.9 來源已簽署並部署。CHANGDAR 將三個下載腳本均判定為 Valid。下載的安裝腳本以 `-?` 在 AllSigned 的子 PowerShell 程序成功載入，過程不註冊裝置也不安裝 CLI。Linux 獨立驗證了腳本簽章、時間戳記、指定的終端／根憑證及 CRL。詳見 `docs/company-ai-internal-signing-production-validation-2026-10-24.json`。先前用於建立信任的工具組為 1.0.1，目前用於 1.2.3 來源的 PS1 簽署工具組為 1.1.3。IT 專用且僅含公開憑證的發送套件是 `examples/deployment/archive/releases/company-ai-trust-20261024.zip`，員工安裝程式不會部署電腦範圍的信任。

B 的 root 操作員可在獲准使用的虛擬機器系統管理員 PowerShell 已開啟時，透過 libvirt 的鍵盤與螢幕擷取功能管理主控台。虛擬機器毋須啟用 SSH、WinRM 或 QEMU guest agent，這些服務均未啟用。透過主控台送出按鍵須使用英文輸入模式，兩次按鍵間須留足釋放按鍵的時間。輸入前請確認前景終端機，並避免多人同時輸入。虛擬機器的 hosts 將入口網站指向 B 的 192.168.1.88，保留 HTTPS 主機名稱與憑證驗證並避開路由器的 hairpin SNAT。原 hosts 檔在同目錄備份為 `hosts.company-ai-before-20261024`。公司 Nginx 繼續套用既有網路允許清單。

## 首次註冊

1. B 的操作員用 `install_internal_ca.py` 安裝 `internal_ca.py`。只有 root 可讀取 CA 私鑰、密碼及登錄資料。公開 CA 憑證有標為 critical 的 Code Signing EKU，路徑長度為零，不能簽發 TLS 憑證。
2. 在 CHANGDAR 以系統管理員身分、加上 `-NoProfile` 開啟 PowerShell。原先所有層級的執行政策皆為 Undefined，因此實際採用 Windows 用戶端預設的 Restricted。在執行已審查的簽署工具組前，請先為簽署虛擬機器帳號明確設為公司核准的 RemoteSigned。這是虛擬機器佈建步驟，工具不會變更員工帳號的政策。
3. 下載 `https://changdar-server.mooo.com/company-ai/signing/CompanyAI-SigningTools.zip`，將 SHA256 與操作員獨立提供的值比對後解壓縮，只解除已審查工具腳本的封鎖。執行 `New-CompanySigningRequest.ps1`。它會建立 RSA3072 電腦金鑰、停用兩項匯出政策，把金鑰留在 Windows CNG，只將公開的 CSR 以 PUT 送給 B。重複執行會保留原金鑰。
4. 將畫面顯示的 `csr_sha256` 交回 B 的操作員。限 root 使用的 CA CLI 只會對符合雜湊的請求簽發憑證，並要求專用主體、有效簽章及僅供簽署的用途限制。

   ```bash
   /usr/bin/python3 /opt/company-ai-code-signing/internal_ca.py issue \
     --csr /var/lib/company-ai-signing-incoming/request.csr \
     --expected-sha256 HASH_REPORTED_BY_THE_VM
   ```

5. 在同一個虛擬機器帳號和工具組內執行 `Complete-CompanySigning.ps1`。它會檢查指定根憑證、CSR 的確切身分，以及簽發者與終端憑證的限制。先加入指定的根憑證，使 Windows 可下載其 CRL，完整通過線上撤銷檢查後才信任發行者。檢查失敗會移除剛加入的根憑證。工具將簽發的公開憑證配對到既有的不可匯出金鑰，以 SHA256 與時間戳記簽署已審查的腳本，再交由 Windows 驗證每個簽章。上傳至 B 的內容僅有公開憑證、清單及已簽署的腳本。將畫面顯示的已簽署 ZIP 雜湊交回操作員。上傳 ZIP 後仍須另行核准發布。
6. B 的操作員需比對傳回的上傳檔案與雜湊、已核准的未簽署來源、指定發行者及 Windows 驗證結果，再準備及部署不可變的簽署來源發布包。所有檢查通過前保留原本的未簽署下載。這項操作無須變更認證登錄資料或模型政策。

工具組 1.1.3 的來源與已審查的正式版 1.2.3 PS1 逐位元組相同，包含正式入口網站、預設安裝兩項工具、常駐程序的相容性處理及含優先指令 PATH 的受管理 Codex 預設值。簽署後不得更改來源、編碼、入口網站或換行格式。

## 員工端信任設定

IT 經既有端點管理程序，將公開根憑證部署到「受信任的根憑證授權單位」（Trusted Root Certification Authorities），將公開發行者憑證部署到「受信任的發行者」（Trusted Publishers）。`Install-CompanyAITrust.ps1` 是由 IT 明確執行的獨立工具，一般員工安裝流程不會執行。它需要從獨立管道取得根／發行者憑證的 SHA256 指紋，驗證僅供 Code Signing 的用途，先只安裝指定的根憑證，完成線上撤銷驗證後才信任發行者。失敗會移除剛加入的根憑證。預設範圍為 CurrentUser，也支援 IT 使用 LocalMachine。此工具不更改執行政策，也不匯出或匯入私鑰。初次信任須透過已獲授權的 IT 管道佈建，單靠簽章無法讓尚未受信任的私有 CA 取得信任。

Windows 驗收必須使用員工實際將套用的執行政策與公司信任設定。Restricted 會封鎖所有 PS1，即使簽章有效也一樣。RemoteSigned 或 AllSigned 應由公司政策選定，員工安裝程式不會變更。外部使用者的公開信任鏈不包含這個內部發行者。

## CA 維運與撤銷

`company-ai-code-signing-crl.timer` 在 B 上每天以離線方式更新一份有效七天的 CRL。請監控計時器與 `pki.json` 中的 CRL 到期時間。過期的 CRL 必須視為驗證失敗，並持續啟用線上撤銷檢查。

```bash
systemctl status company-ai-code-signing-crl.timer company-ai-code-signing-crl.service
python3 /opt/company-ai-code-signing/internal_ca.py refresh-crl
python3 /opt/company-ai-code-signing/internal_ca.py revoke --serial CERTIFICATE_SERIAL
```

同一個 CSR 不能為已撤銷金鑰重新簽發憑證，需明確產生新的簽署金鑰。用戶端可能快取仍在有效期內的 CRL。發生事件時，IT 也須發送撤銷發行者信任／移除憑證的設定，或適當的快取更新政策。僅發布新的 CRL 無法保證所有用戶端立即撤銷。

根 CA 的私密檔案在 `/var/lib/company-ai-code-signing`（目錄 0700、檔案 0600），僅限 root 的備份位於 `/var/backups/company-ai-code-signing`。請保留受保護的離線備份。這些目錄不得納入原始碼發布包、網站根目錄、虛擬機器工具組或員工信任套件。公開目錄僅包含根 CER、發行者 CER、CRL 與公開中繼資料。B 的系統 TLS 信任設定不受影響。重新初始化會保留 CA。若既有狀態不完整，應由操作員恢復原狀，而非產生新的 CA 身分。

Nginx 的兩個上傳位置只接受來自簽署虛擬機器 /32 與操作員本機 loopback 的 PUT，上限分別為 16 KiB／2 MiB。CA 簽署不提供 HTTP 端點。公開 PKI／工具組下載沿用已部署的公司下載網路允許清單。虛擬機器 IP 變更時，確認新位址後，只更新專門允許該機器上傳的規則。

## 回復

還原先前僅限 root 讀取的 Nginx 設定片段，以 `nginx -t` 檢查後再重新載入 Nginx。只有在整套 PKI 完全停用後才可停用 CRL 計時器，已發出的憑證仍依賴其 CRL 端點。保留 CA 狀態及已簽署產物以供稽核。停用此授權單位時，IT 只從所選 Windows 憑證存放區移除已記錄指紋的根／發行者憑證。保留其他憑證，並避免倒回登錄資料而重新啟用已撤銷金鑰。
