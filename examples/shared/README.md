# Shared configuration and host integrations

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

`config.py` provides `read_service`, `read_services` and operations that select settings for an individual service. They read and validate named sections from the same central TOML file. Existing process environment variables take precedence. `examples.deployment.cli` handles process start-up, Docker Compose and importing legacy settings, so applications can read their configuration independently of the deployment tools.

`host.py` provides the management service's `HostIntegrations` interface for notification caches, media paths and stream overlays. Callers use `examples.shared.host.integrations`, and the host supplies the operations during application assembly.

Integrations load on demand. If a host capability is unavailable, the affected route returns HTTP 503 before performing any side effects. Core account, usage and deployment-registration operations can run independently of the notification and streaming packages.

The [shared runtime](runtime/README.md) provides PostgreSQL and HTTP connection pools, cancellable I/O, job-service bindings, background supervision, concurrency limits and usage attribution across products. LiteLLM proxy configuration lives in `examples/litellm`. WebUI assembly lives in `examples/openwebui`. The adapter in `examples.identity.adapters.webui` loads the host when an operation needs to look up the authenticated user.
