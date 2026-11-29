# Cross-service diagnostics

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

Run these measurement and output checks explicitly from a source checkout. They are one-off tools and are excluded from service wheels. Run the modules from the repository root with the appropriate Python environment. The tools use the normal Python module search path.

```bash
python -m examples.deployment.diagnostics.ocr_corpus --help
python -m examples.deployment.diagnostics.ocr_score --help
python -m examples.deployment.diagnostics.ocr_local_matrix --help
python -m examples.deployment.diagnostics.ocr_local_score --help
python -m examples.deployment.diagnostics.company_data_artifact_audit --help
python -m examples.deployment.diagnostics.gemini4_smoke --help
python -m examples.deployment.diagnostics.model_capacity --help
```

OCR inference needs the appropriate GPU and SDK environment. Checking Office outputs requires the company Office container. The Gemini smoke test, capacity measurements and live inference contact real services. The offline checks for this reorganisation exercised only the entry points. Keep private documents, credentials and raw diagnostic outputs in the designated private directories. Published reports contain de-identified measurements.

Use `model_capacity` to measure capacity. The workload JSON must include `model`, `profile` and `requests`. Each request supplies `label`, `messages`, `max_tokens` and `input_tokens_tokenizer`. Select a model already available on the target gateway or WebUI. The tool does not deploy models.

```bash
python -m examples.deployment.diagnostics.model_capacity workload.json --output /tmp/model-capacity.json
```

By default, `--root` is the current working directory, which the tool uses to find the central configuration. The output records the model used. Save a copy of the workload with its `model` for each run and write the results to `artifacts/` or a private directory outside the repository. Keep `docs/` for operating and design documentation. Store per-run reports, source packages and previews separately.
