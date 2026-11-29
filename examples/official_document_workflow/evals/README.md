# Official document acceptance tools

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

These tools ship with the document package. Importing them opens no connections and requires no `tests` package. At runtime they use the central configuration at the repository root and expect Open WebUI in the service's Python environment. `examples/README.md` contains the service index. The former stand-alone document scripts in the root of `examples` have been removed.

## Local documents and attachment groups

Start by listing the files. This step runs neither OCR nor a model.

```bash
python -m examples.official_document_workflow.evals.sample_corpus --input-root example_files
```

By default each top-level PDF or Office file constitutes one case. Provide an explicit JSON manifest for multiple attachments or cases in subdirectories.

```json
[{"name": "函文與附件", "files": ["函文.doc", "附件.pdf"]}]
```

```bash
python -m examples.official_document_workflow.evals.sample_corpus \
  --input-root example_files --manifest /path/to/cases.json \
  --execute --output test_outputs/document-acceptance \
  --config config.local.toml
```

`--cases 1,5` selects numbered entries from this inventory. Omit the option to select all cases. An empty string or invalid number is rejected before execution. Only selected cases are inventoried, hashed and run. Each manifest entry must satisfy the `name` and `files` contract. Case numbers follow the current directory or manifest order and can differ from the old scripts. Run the tests in the service environment with Open WebUI and the document dependencies installed. The tool reads its settings once, by default from the document Function valves in the PostgreSQL database at `DATABASE_URL`. To supply valves directly, pass `--settings valves.json`. `--config` selects the central TOML file and its `[webui]` section. Existing process environment variables take precedence.

Choose an output directory that does not yet exist. It will contain source and code hashes, model requests and responses, extracted text, reports and PDF, Word and CSV files. These may contain private data. Use the ignored `test_outputs/` directory. The tool uses private permissions and preserves the sources. It does not publish to WebUI file storage, import EIP calendar entries, or use the persistent analysis cache or production continuation state. Each case allows up to 15 main analysis requests. Other OCR and review requests obey the production service settings and can incur additional costs. A temporary provider failure stops the remaining cases. The report retains completed outputs and items awaiting confirmation. Format checks and run completion establish execution evidence. Semantic correctness requires a separate review.

## Downloading acceptance attachments from EIP

The former scripts' embedded accounts, dates and document numbers have been removed. This tool works independently of WebUI account bindings. It reads `EIP_SAMPLE_ACCOUNT`, `EIP_SAMPLE_PASSWORD` and `EIP_SAMPLE_IDENTITY` from the environment. Enable a dedicated `[eip_samples]` section in your private TOML as described in the public root template, or use your existing secret injection. Process environment settings take precedence. Keep credentials out of the command line and manifest.

```bash
python -m examples.official_document_workflow.evals.eip_samples --execute \
  --folder sign --document-id DOCUMENT_ID --start 2026-10-01 --end 2026-10-02 \
  --output test_outputs/eip-sample --config /private/config.toml
```

Before downloading, the tool verifies the signed-in identity and confirms that the requested document appears on the first page of the user's selected list. Narrow the date range if the document is absent. The tool writes `manifest.json` only after downloading all attachments. A failed download leaves its directory for diagnosis. Use a new directory when retrying.

Use the same local acceptance workflow on the downloaded files.

```bash
python -m examples.official_document_workflow.evals.sample_corpus \
  --input-root test_outputs/eip-sample/inputs --manifest test_outputs/eip-sample/manifest.json
```

Add `--execute --output NEW_DIRECTORY` and the service settings to start OCR and model calls. Download and acceptance are separate operations, so local reruns require no further EIP login.

## Converting CSV for direct import

```bash
python -m examples.official_document_workflow.cli.prepare_calendar_csv downloaded.csv --output direct-import.csv
```

The converter preserves UTF-8 and the existing handling of percent signs and plus signs. It keeps existing output files and makes no connection or write to EIP.
