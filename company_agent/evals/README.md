# Evaluation tools

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

Administrators can use these tools to validate synthetic tasks. Tools that require PostgreSQL must use isolated test schemas and synthetic data. Use the normal application entry point for production chat.

| Module | Purpose and cost |
| --- | --- |
| `comparison` | Compares the company assistant with a single Argon model on 24 questions in four groups. By default it exports offline cases. Paid runs require `--live`, an explicit development account and a batch budget. |
| `data_replacement` | Paired evaluation with fixed sources, tools and other roles, varying only the data model. The default exports offline cases. |
| `scenario_suite` | Multi-scenario evaluation billed to the user. Uses production role and auxiliary model settings. Requires `--live`, `--owner` and a budget. |
| `hard_cases` | Difficult questions, synthetic sources and independent verification for `scenario_suite`. |
| `benchmark` | Shared model comparison, cost accounting and verification functions used by the scenario tests. |
| `capacity` | Tests multi-user scheduling and queue capacity in random PostgreSQL schemas. Produces real PDF and Word files with simulated model and OCR delays. It does not connect to NAS, EIP or paid models or change production limits. |
| `smoke` | Generates synthetic Word and PowerPoint documents. The default uses a model double. Use `--live` for an actual model. |
| `smoke_vision` | One paid image interpretation test for an explicitly selected user. |
| `smoke_research` | Queries public sources through an authorised Tavily connection and consumes its allowance. |

Run individual modules with `python -m company_agent.evals.MODULE`. Running every module would initiate external calls because `smoke_research` connects immediately. For routine automated regression, use the unittest commands in the [company assistant README](../README.md).

`benchmark`, `comparison`, `data_replacement`, `scenario_suite`, `smoke`, `smoke_vision` and `capacity` share `runner`. Each run owns a PostgreSQL pool scope and closes models and cleans up its isolated schema, including on configuration, report-writing or cancellation failures. Cases, scoring and live authorisation remain specific to each tool. The runner reserves a budget before sending a request and settles known costs. A failed request whose cost cannot be confirmed retains the reservation. JSON reports use atomic replacement through a temporary file in the same directory. The main tracked report records completion, failure or cancellation in `execution`. Cleanup failures preserve the original execution error.

`sandbox.py` provides isolated schemas, state keys and checkpoints. `fixtures.py` supplies shared synthetic workbooks. Evaluations run independently of `company_agent.tests`. The production wheel omits test code. Run tests from the repository.

Evaluations require the workspace's `examples/litellm/config.yaml` and a configured service environment. Installing the package does not configure keys or models. Historical results apply to the versions tested.

## Model comparison

Export the offline cases and manifest first, then check the cases, sources and model settings.

```bash
python -m company_agent.evals.comparison --output artifacts/evals/comparison-manifest.json
python -m company_agent.evals.data_replacement --output artifacts/evals/data-replacement-pack
```

`comparison` supports paired company assistant and single-model runs. File-based questions are excluded from the denominator for the chat-only group without tools. Routing options include `company_hybrid_lite`, `company_mixed`, `company_hybrid_data_argon`, `company_chat_lite` and `company_chat_argon`. Specialist Office routing supports `company_specialist_lite` and `company_specialist_data_argon`. [Role policies and delivery contracts](../../docs/company-agent-optimization-design-2026-10-17.md)

Real model runs require `--live --owner USER --billing-key-file /private/dev-key.json --budget-usd AMOUNT`. Supply an ordinary metered development key with an explicit model allowlist. The batch budget cannot raise the gateway quota. Reconcile spend and revoke the temporary key afterwards. Record different versions, sources and batches separately.

## Replacing the data role's model

`data_replacement` includes 22 direct data tasks and four full workflows. Missing-data and tool-limit controls are scored separately from positive cases. Two rounds per case by default produce 104 paired jobs. The two configurations change only the data model. The other seven roles, source bytes, tools, reasoning level, output allowance and timeouts stay fixed.

For a trial use `--cases D02 D14 D17 W01 --repeats 1`. Up to two role pairs run concurrently. Workflows run in sequence, with costs tracked per job. `--source-report` can select a prior report in a private directory to reuse sources after checking their SHA. The tool does not search the repository for old experiments. `--model-lock-dir` limits concurrent use of the same model across processes. Give each process its own PostgreSQL schema.

An independent oracle hidden from the models checks numbers, tool success receipts, source SHA, preservation of the workbook package and recalculated formulae. Wrong data types, formats or labels count as failures. Store reruns separately from the original results. A candidate must pass quality and operational boundary checks before comparing cost per success and delivery time. Candidates have no automatic effect on production.

## Scenarios and capacity

`scenario_suite` covers document creation and partial revision, Excel statistics, conflicting sources, cross-role delivery, permission denial and forged instructions in documents. It also reads synthetic CAD structures. `public_research` uses the user's Tavily permissions and quota. The other cases use synthetic files without connecting to NAS or EIP.

Per-question call limits, timeouts and auxiliary model costs operate within the overall batch budget. Rates come first from `examples/litellm/config.yaml`, then from the installed LiteLLM price list. An unknown rate prevents dispatch. Reports record questions, independent checks, roles, timings, calls, sources and outputs. Unknown costs retain their reservation.

Set `COMPANY_AGENT_TEST_DATABASE_URL` and `EIP_TEST_DATABASE_URL` for capacity tests.

```bash
python -m company_agent.evals.capacity --users 50 --output artifacts/evals/capacity.json
```

This measures local scheduling, waiting time, capacity released by cancellation and capacity for pending work with simulated model and OCR delays. Cloud provider rate limits and production concurrency settings are separate.

## Storing results

Keep per-round JSON and CSV, blind review packs, source packs and previews under the ignored `artifacts/` directory or in a private directory outside the repository. `docs/` holds current designs, procedures and API contracts. Older comparison and capacity experiments have been moved out of the repository. Revalidate with the current code, sources and configuration when rerunning.
