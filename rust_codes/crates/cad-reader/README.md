# CAD reader

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

The delegated engineering Agent uses this Rust executable to inspect a single owner-verified DXF or DWG drawing. The worker starts it inside the same offline Bubblewrap sandbox as the Office reader. Install `cad-reader` beside `company-agent-worker` when packaging the native deployment. Building the release workspace builds both executables.

The reader returns entity counts, layer and block information, paginated text and geometry, and the number of external references. The maximum drawing size is 20 MB and each page contains up to ten matching records. The Agent includes the input digest in the tool receipt. The `full_drawing_verified` field is always false because these results describe the drawing structure and visible text.

The engineering Agent can also create an R2018 DXF draft from specified lines, circles and single-line labels. A text edit requires a previous read of the same source, its SHA-256 digest, the entity handle and the exact original text. The worker reopens the private result and checks the drawing. Replacing a label in a supported flat DXF preserves all other bytes.

[繁體中文](README-zh-tw.md)
