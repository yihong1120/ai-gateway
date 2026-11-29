# CAD 圖檔讀取器

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

工程 Agent 使用此 Rust 程式檢視已核對擁有者的 DXF 或 DWG 圖檔。背景執行器會在與 Office 讀取器相同的離線 Bubblewrap 沙箱內啟動它。打包時，請將 `cad-reader` 與 `company-agent-worker` 放在同一個目錄。建置整個 release 工作區會同時產出這兩個執行檔。

讀取器可回傳圖元數量、圖層與圖塊資訊、可分頁查詢的文字與幾何資料，以及外部參考數量。單檔上限為 20 MB，每頁最多十筆符合條件的資料。Agent 會在工具收據中記錄來源檔案的雜湊。查詢結果只涵蓋圖檔結構與文字，因此 `full_drawing_verified` 固定為 false。

工程 Agent 可依指定的線段、圓與單行標示建立 R2018 DXF 草稿。修訂文字前須先讀取相同來源，並提供來源的 SHA-256、圖元識別碼及完整原文。工作程序會重新開啟草稿並檢查圖面。在支援的平面 DXF 中更換標示時，其餘位元組會完整保留。

[English](README.md)
