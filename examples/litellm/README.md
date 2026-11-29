# LiteLLM configuration and deployment

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

This directory contains the native LiteLLM and vLLM YAML files and their public documentation. The root Compose file manages the containers.

| File | Responsibility |
| --- | --- |
| `config.yaml` | Authoritative model catalogue, rates, routes and production policies |
| `[litellm]` in the root `config.example.toml` | Environment template. Keep real values in the ignored `config.local.toml`. |
| `profiles/dev.yaml` | Native development policy overrides. The model list comes from `config.yaml`. |
| Root `pyproject.toml` and `uv.lock` | Dependency declarations and version lock shared by the Python services |
| Root `docker-compose.yml` | Starts and restarts the LiteLLM container |
| `local/vllm.example.yaml` | Generic native vLLM backend template |

Cloud projects, regions, endpoints and credential paths use LiteLLM's native `os.environ/NAME` references. YAML specifies numeric policies, model aliases, rates and token limits. Python does not override them.

## Starting LiteLLM

```bash
cp -n config.example.toml config.local.toml
chmod 600 config.local.toml
# After entering the deployment settings:
ai-gateway compose litellm up -d
```

The CLI selects the root Compose file and the `litellm` profile, passes only `[litellm]` as the service's configuration and disables automatic loading of a legacy `.env` by Compose. Set `VERTEX_CREDENTIALS` to an absolute path. Docker mounts it read-only at the same path, which native services also use. [Docker profiles and image builds](../deployment/README.md#docker-entry-points)

Compose manages the production container. The separate LiteLLM systemd template was retired. To run a separate native runtime in the foreground, set `LITELLM_EXECUTABLE`, `LITELLM_CONFIG_PATH`, `LITELLM_HOST` and `LITELLM_PORT`. The following command reads the central configuration.

```bash
ai-gateway exec litellm -- '{LITELLM_EXECUTABLE}' --config '{LITELLM_CONFIG_PATH}' --host '{LITELLM_HOST}' --port '{LITELLM_PORT}'
```

Development setup reads the native YAML once, merges development policy and passes the environment settings each model requires. The local model's development connection comes from the central TOML. Development has its own database and management key. After configuration changes, regenerate the development snapshot and restart the affected services. [Development setup](../deployment/dev/setup.py)

## Gemini 4 models

All four models use Vertex AI with `VERTEX_PROJECT`, `VERTEX_LOCATION` and `VERTEX_CREDENTIALS` from `[litellm]`. Use the public model names below. First verify that the project has access to the models and that the chosen region is supported. The central template uses `global`.

| Model name | Upstream | Default cloud thinking level |
| --- | --- | --- |
| `gemini-4-neon` | `vertex_ai/gemini-4-neon` | `high` |
| `gemini-4-hydrogen` | `vertex_ai/gemini-4-hydrogen` | `high` |
| `gemini-4-carbon` | `vertex_ai/gemini-4-carbon` | `medium` |
| `gemini-4-argon` | `vertex_ai/gemini-4-argon` | `medium` |

Selecting Default for reasoning in Open WebUI uses the cloud defaults above. Gemini 3.8 and Gemini 4 have fixed temperatures. The routes use `additional_drop_params: [temperature]` to remove values sent by older clients. LiteLLM validates the remaining parameters. Cloud and LiteLLM defaults or explicit client settings determine output budgets and request timeouts. Omitting `max_tokens` does not request a full million-token answer. Input, thinking and response share the 1,048,576-token Gemini 4 window. Outputs beyond a single segment require an explicit budget and continuation support. LiteLLM continues automatically according to `supports_continuation` in the model price list. [Hydrogen](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/gemini/4-hydrogen) · [Carbon](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/gemini/4-carbon) · [Argon](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/gemini/4-argon)

Neon became generally available on 18 November 2026 with `global`, `us` and `eu` support, tool calling and structured output. A single synchronous output defaults to a maximum of 65,536 tokens. On 26 November 2026, Vertex global Standard PayGo rates per million tokens were USD 3.00 for input, 15.00 for output including thinking, and 0.15 for cache reads. [Google Cloud model specification](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/gemini/4-neon) · [Google Cloud pricing](https://cloud.google.com/model-garden/pricing)

The OpenAI-compatible endpoint in LiteLLM 1.111.0 translates `reasoning_effort` values `low`, `medium` and `high` into Gemini thinking levels. It rejects `xhigh`. [LiteLLM Hydrogen guidance](https://docs.litellm.ai/blog/gemini-4-hydrogen)

LiteLLM price list coverage, checked on 26 November 2026, was as follows.

| Price source | Neon | Hydrogen | Carbon | Argon |
| --- | --- | --- | --- | --- |
| Offline table in the LiteLLM 1.111.0 wheel | Absent | Included | Included | Included |
| Online upstream LiteLLM price list | Included | Included | Included | Included |

Neon's `model_info` specifies Standard, Priority and Batch rates for input, output and cache reads, and the 1.1× multiplier for US and EU regional endpoints. This allows generation cost estimates with the bundled 1.111.0 table alone. Update these explicit rates when Google changes pricing. Tools such as Google Search grounding are separately billed. Their pricing and model capabilities such as continuation come from an online or custom price list that includes Neon.

The five Azure models have `azure_ai/...` price entries. This configuration also pins `model_info.base_model` and explicit deployment rates for input, output and cache. The 1.109.1 SDK estimated cost correctly when given `base_model`. However, removing manual rates from the running proxy resulted in zero recorded cost in `LiteLLM_SpendLogs` for a successful Kimi K2.5 request. Retain the Azure rates until verified through the proxy. Hydrogen, Carbon and Argon have recorded non-zero spend with LiteLLM's price list alone. [PyPI](https://pypi.org/project/litellm/) · [Upstream price list](https://github.com/BerriAI/litellm/blob/main/model_prices_and_context_window.json)

The global Standard PayGo rates recorded on 13 November 2026 were USD 1.50/7.50/0.075 per million tokens for Hydrogen (input/output including thinking/cached input). Carbon's promotional net rates were USD 2/10/0.10 through 30 November 2026. Vertex applies the promotion as a billing credit. LiteLLM estimates usage at the net rate. From 1 December 2026, Carbon and Argon are listed at USD 4/20/0.20. Rates for these three models follow the table loaded by LiteLLM. Recheck loaded rates when the promotion ends or the region or service tier changes. [Google Cloud pricing](https://cloud.google.com/model-garden/pricing)

Restart existing Compose containers after configuration changes to load the model list.

```bash
ai-gateway compose litellm restart litellm
```

Regenerate the development snapshot as described above. For a virtual key with a model allowlist, add new models to that key before they can appear in its `/v1/models`.

If development inference reports `Your default credentials were not found`, check the generated `litellm.json` for `VERTEX_PROJECT`, `VERTEX_LOCATION` and `VERTEX_CREDENTIALS` from the central TOML. Confirm the service account can read the credential file. Updating the model list in `litellm.yaml` alone does not update the service environment. Update the connection via `model_environment` in development setup, preserve the development database and management key, then restart `ai-gateway-dev-litellm.service`. Verify upstream credentials with a minimal inference request as well as listing `/v1/models`.

## Cloud output limits

These figures describe official capabilities. They are not repeated in YAML and do not set the default budget when `max_tokens` is omitted. For longer output, the client should supply a `max_tokens` value within the provider's limits.

| Model | Official maximum output tokens |
| --- | ---: |
| Gemini 4 Neon/Hydrogen/Carbon/Argon | 1,048,576 |
| Gemini 3.5 Flash-Lite/3.8 Flash | 65,536 |
| Claude Sonnet 5/Opus 5 (Vertex) | 128,000 |
| Kimi K2.5/K2.6 (Azure) | 262,144 |
| Grok 4.6 (Azure) | 128,000 |
| DeepSeek V4 Flash/Pro (Azure) | 128,000 |

The official Azure catalogue gives DeepSeek a limit of 128k. LiteLLM 1.109.1 lists 384,000 for `azure_ai/deepseek-v4-*`. YAML does not override this capability entry. Explicit client output budgets must respect the deployed Azure limit. [Flash-Lite](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/gemini/3-5-flash-lite) · [Flash](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/gemini/3-8-flash) · [Sonnet](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/partner-models/claude/sonnet-5) · [Opus](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/partner-models/claude/opus-5) · [Kimi K2.5](https://ai.azure.com/catalog/models/Kimi-K2.5) · [Kimi K2.6](https://ai.azure.com/catalog/models/Kimi-K2.6) · [Grok](https://ai.azure.com/catalog/models/grok-4.6) · [DeepSeek Flash](https://ai.azure.com/catalog/models/DeepSeek-V4-Flash) · [DeepSeek Pro](https://ai.azure.com/catalog/models/DeepSeek-V4-Pro)

## Local inference

The `local-model` profile in the root `docker-compose.yml` can serve different model families. Create a private backend configuration, preserving any existing file.

```bash
cp -n examples/litellm/local/vllm.example.yaml vllm.local.yaml
chmod 600 vllm.local.yaml
```

`[local_inference]` in the central `config.local.toml` stores five container settings.

| Variable | Purpose |
| --- | --- |
| `LOCAL_INFERENCE_IMAGE` | vLLM image version |
| `LOCAL_INFERENCE_MODEL_PATH` | Model directory on the host |
| `LOCAL_INFERENCE_CONFIG_PATH` | Absolute path to the private `vllm.local.yaml` |
| `LOCAL_INFERENCE_GPU_ID` | GPU to use |
| `LOCAL_INFERENCE_HOST_PORT` | Inference port on the host |

Set the model, `served-model-name`, tool and reasoning parsers, chat template, context, batch, KV cache and GPU memory options directly in native vLLM YAML. There is no Python parameter-mapping layer. Choose settings for the model in use. Gemma parsers and resource limits are model-specific. Compose mounts the host model directory at `/models/model`. Use that container path for `model` in YAML. Keep `host: 0.0.0.0` and `port: 8000` from the template and configure the exposed host port separately as above. [vLLM serve arguments](https://docs.vllm.ai/en/v0.31.0/configuration/serve_args/)

```bash
ai-gateway compose local-model up -d
```

LiteLLM's upstream connection belongs in `[litellm]` and uses `LOCAL_MODEL_API_BASE`, `LOCAL_MODEL_API_KEY` and the development override `LOCAL_MODEL_DEV_API_BASE`. Keep the gateway master key and cloud credentials out of the inference container. Use a separate configuration and Compose project for each instance, for example `ai-gateway --config config.second.local.toml compose --project second-model local-model up -d`. Match `served-model-name` to the catalogue's `litellm_params.model` without the `openai/` prefix. For the `local-model` template, set `model: openai/local-model` for the route and choose `model_info` for the model's actual capacity. The existing public alias `gemma-4-12b` and upstream ID `gemma-4-12B-it-exl3-4.00bpw_mul1` remain compatible. Generic deployment does not change consumer permissions automatically.

Include the private ingress server fragment in the existing host Nginx `http` block. By default it listens only on `127.0.0.1:5002`, allows loopback, forwards to `127.0.0.1:5003` and exposes only the models and chat APIs. Set the listen IP, source allowlist and upstream for the target host, then place the fragment in the existing `http` include directory. If a former separate Nginx instance already occupies `5002`, check its purpose and management first. The operator must retire it and confirm the port is free before reloading the existing Nginx with the new fragment. On a host already loading `/etc/nginx/conf.d/*.conf`, use the commands below. [Nginx server fragment](../deployment/nginx/local-inference-upstream.conf.example)

```bash
sudo install -m 0644 examples/deployment/nginx/local-inference-upstream.conf.example /etc/nginx/conf.d/local-inference-upstream.conf
sudo nginx -t
# Reload the existing Nginx service after the syntax check passes.
sudo systemctl reload nginx
```

The fragment is intended for the existing `http` context. It has no separate `events` or `http` wrapper and starts no separate Nginx process or inference proxy unit.

Before switching an existing installation, check the container project, model options and Nginx listeners for port conflicts. Updating a source template does not switch host services. [Gemma deployment history and capacity evidence](../../docs/gemma4-remote-inference.md)

## Runtime compatibility

Install the native LiteLLM runtime with Python 3.12 or later using the root `litellm` dependency group, in an environment separate from the application.

The lockfile pins LiteLLM 1.111.0, proxy extras 0.4.118.post1, Prisma 0.15.0 and matching dependencies. The native environment also includes Google Gen AI SDK 1.75.0 so Claude Code can count Vertex Gemini messages, system prompts and tool definitions via `/v1/messages/count_tokens`. Development setup handles pinned-version Prisma compatibility and client generation when initialising the isolated environment. Revalidate version changes in isolation. The foreground command assumes an initialised native runtime. When installing outside development setup, initialise and verify the matching Prisma client and runtime yourself. [Root lockfile](../../uv.lock) · [Installation guide](../../CONTRIBUTING.md) · [Development setup](../deployment/dev/setup.py)

Before switching versions, back up the database, settings, key and budget policies, and service entry points. Validate against an isolated database first. A normal code rollback retains the current database to preserve new usage and key revocations. Base rollback operations on the matching release receipt saved on the target host.

## Verification and records

The WebUI smoke test checks the signed-in user's model list, chat streaming and optionally billing. Development verification checks the isolated environment's model list, database readiness, global concurrency policy and OIDC redirect. Existing budget tools, diagnostics and Codex acceptance tests each retain their own scope. Actual inference consumes model quota and requires an explicit run. The stand-alone LiteLLM upgrade smoke test has been retired. These checks do not reproduce its full protocol matrix or verify maximum concurrency. [WebUI smoke test](../openwebui/README.md#manual-smoke-test) · [Development verification](../deployment/dev/README.md) · [Diagnostics](../deployment/diagnostics/README.md)

Historical deployment evidence is recorded separately. The legacy model migration, unused Word MCP and host-specific upgrade tools have been removed. This directory contains workspace deployment sources and is excluded from the application wheel. [LiteLLM validation record](../../docs/litellm-1.106.4-production-validation-2026-10-27.json) · [Open WebUI upgrade record](../../docs/openwebui-upgrade-0.12.4-2026-10-27.md) · [LiteLLM configuration reference](https://docs.litellm.ai/docs/proxy/configs)
