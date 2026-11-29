# Shared runtime

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

Code that previously lived at the repository root now lives in `examples.shared.runtime`. Callers import this package directly.

| Module | Responsibility |
| --- | --- |
| `database` | PostgreSQL pool scope, transaction connections and release of shared resources |
| `http_clients` | Named, application-owned HTTP clients and consistent configuration |
| `io` | Adapting blocking operations and waiting for transactions already in progress on cancellation |
| `workers` | Worker health, backoff and recovery |
| `jobs` | Binding the job service to its application |
| `concurrency`, `usage` | Limits for documents, OCR and models, and attribution of usage to a verified identity |
| `chat`, `progress` | The current chat branch, job observation and progress reported to clients |
| `module_registry` | Dynamic module references and bounded eviction |
| `modules` | Declaring optional hosts, workers and circular dependencies at the top of a file while retaining on-demand loading |
| `installation` | Idempotent installation of application extensions and recovery from failed installation |
| `retention` | Capacity reporting and an explicitly invoked cache-cleaning CLI |

Product applications assemble their own components. `examples.openwebui` provides the WebUI factory, launcher and integration with the user lookup adapter. LiteLLM's deployment directory holds proxy settings. The runtime manages local transactions, OCR scheduling and background-job recovery.

Run `python -m examples.shared.runtime.retention --help` for the capacity-reporting command. Cleaning requires explicit selection criteria and the apply option. Importing the package does not run it.

Declare ordinary Python dependencies at the top of the file. Put type-only dependencies in a `TYPE_CHECKING` block there. When an import must wait for settings, an optional host or worker, a circular dependency or an isolated test fixture, declare the fixed module name at the top with `ModuleReference` and resolve it at the point of use. This uses Python's import lock and module cache without retaining user data, credentials or a second copy of the module. WebUI's `app.py` loads settings before `_host.py` assembles the host. The standalone MCP service runs independently of WebUI. `tests/test_import_layout.py` checks the repository for imports inside functions or after executable statements.
