# Official document workflow

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

For installation, testing and release procedures, see the [contributor guide](../../CONTRIBUTING.md).

This package contains the official document workflow. The former top-level package and its compatibility import aliases have been removed.

| Directory | Responsibility |
| --- | --- |
| `api/`, `frontend/` | EIP and upload workbench routes, lifecycle and user interface |
| `application/` | Uploads, EIP batches, background jobs and stage results |
| `domain/` | Data contracts and pure rules for documents, dates and calendars |
| `services/` | Models, OCR, output and continuation |
| `infrastructure/` | EIP and Office adapters, PostgreSQL storage |
| `adapters/` | WebUI Pipe ABI |
| `cli/`, [evals/](evals/README.md) | CSV conversion, receipt management and opt-in local acceptance tests |
| `deployment/` | Native OCR configuration and API deployment, distributed separately from the service wheel |

`examples.openwebui` assembles and starts WebUI. `examples.shared.runtime` supplies the shared runtime. Each service receives its dependencies at construction. The workflow retains its handling of partial success, output verification and cancellation. The two unused compatibility adapters for shared resources and usage have been removed. Callers import the shared runtime directly.

The application owns `SharedContentCache`. Services identify intermediate results by the actual content retrieved after authorisation and the processing settings. PostgreSQL combines concurrent requests across users and workers. Office conversion, source extraction, OCR and Word content can be reused. Each user has separate output and calendar records. Once a CSV is ready, the user can open the EIP preview and confirm the import without selecting the PDF again. [How the workbench shares identical attachments](../../docs/eip-connector.md#相同附件的共用處理)

## Shared analysis and per-user synchronisation

Document uploads, automatic EIP jobs and the company assistant use persistent `AnalysisResults`. For the same source versions, content, model settings, prompts and data contract, PostgreSQL coordinates a single model request. Other users who have access to those sources can wait for or reuse its result. Filenames, private upload IDs, EIP flow IDs and dates of receipt neither identify shared content nor grant access to it.

```mermaid
flowchart LR
    A[Each user obtains authorised source attachments] --> B[Document version and analysis settings]
    B --> C[Shared persistent analysis and independent content checks]
    C --> D[User A receipt date and reminders]
    C --> E[User B receipt date and reminders]
    D --> F[User A event checks and write receipts]
    E --> G[User B event checks and write receipts]
```

Shared results cover document grouping, fields, relative periods, meaning and checks on suggested preparations. Model output must pass the response contract. The workflow still checks the source evidence and dates for each user. It calculates relative deadlines from each person's verified date of receipt. Receipt dates, private calendars and write status remain private. Each user retains their own account authorisation, CSV and downloads, checks against existing remote events, confirmation or consent to automatic synchronisation, and write receipts. Each user's existing synchronisation job enforces these boundaries.

Successful analysis survives the seven-day cache for reconstructible content and ordinary service restarts. A change to source versions, model or parameters, prompt or contract creates a separate analysis. One analysis may require several requests, including the main analysis, independent verification and long-document segments. Identical stages can be shared individually. Different attachment combinations and billing connections stay separate. The first company assistant call uses the caller's existing allowance. A cache hit adds no model call or usage and does not use the document service's quota-exempt key.

Shared records also retain the full source text and its structural line numbers. This preserves the original model input even if a later OCR run splits a line differently. Subsequent recipients verify their actual source versions before reusing that evidence. Each recipient's page and text limits still apply. Update the contract identifier when changing the meaning of extraction or analysis. Interface, endpoint and deployment changes alone do not invalidate saved results.

Schema 11 adds `document_analysis_results`, `document_analysis_uses` and `document_analysis_resolutions`. Existing jobs, encryption keys and calendar receipts carry over. Successful results and records of paid requests awaiting verification persist. A timeout, interruption, failure to save or corrupt result prevents an automatic paid retry. An explicitly rejected request has a short back-off. Operators can inspect records without viewing document text.

```bash
ai-gateway exec webui -- python -m examples.official_document_workflow.cli.analysis_records list --state unknown
```

Use `confirm-not-started --scope SCOPE --key KEY --actor OPERATOR --reason EVIDENCE` only when model-side or transport records establish that a request never started. The tool rejects running or successful analyses and stores the reason and original receipt hash. The command itself does not call the model. A timeout is insufficient evidence. Clearing tables or changing expiry times would bypass verification.

Docker builds and profiles are defined at the repository root. Office and CAD use separate images. Build the Office-to-PDF image with `docker build --target eip-office -t ai-gateway/eip-office:1 .`. Start OCR with `ai-gateway compose ocr up -d` alongside the PaddleX API. [Deployment tools](../deployment/README.md#docker-entry-points) · [OCR service](../../docs/paddleocr-vl-service.md)

```bash
ai-gateway exec webui -- python -m examples.openwebui.serve
python -m examples.official_document_workflow.cli.prepare_calendar_csv --help
python -m examples.official_document_workflow.evals.sample_corpus --help
```

Moving the package leaves the production database and running services intact. When updating an installation, update the package, Function source and deployment configuration together. Historical JSON acceptance records retain the paths used for those runs.
