"""Run the Rust workspace and services against disposable databases and loopback peers."""

from pathlib import Path
import os
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

WS = Path(__file__).resolve().parents[1]
ROOT = WS.parent
TARGET = WS / "target/debug"
CRATES = WS / "crates"
CARGO = [
    "--locked",
    "--workspace",
    "--all-features",
    "--manifest-path",
    WS / "Cargo.toml",
]


def check_source_only_build(run):
    """Resolve and compile every Rust service without the Python compatibility sources."""
    with TemporaryDirectory(prefix="ai-gateway-rust-source-") as scratch:
        root = Path(scratch)
        for folder in (
            "rust_codes",
            "company_agent/ui",
            "examples/company_ai_access/ui",
        ):
            shutil.copytree(
                ROOT / folder,
                root / folder,
                ignore=shutil.ignore_patterns("target", "__pycache__", "*.py", "*.pyc"),
            )
        assert not any(root.rglob("*.py"))
        run(
            "cargo",
            "check",
            "--locked",
            "--offline",
            "--workspace",
            "--no-default-features",
            "--release",
            "--manifest-path",
            root / "rust_codes/Cargo.toml",
            "--target-dir",
            TARGET.parent,
        )


def main():
    # Keep toolchain and artifact-cache locations. Application credentials and target
    # databases are set by each test fixture or obtained from its synthetic host.
    env = {
        key: os.environ[key]
        for key in (
            "HOME",
            "PATH",
            "LANG",
            "LC_ALL",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "UV_CACHE_DIR",
            "XDG_CACHE_HOME",
            "DOCKER_HOST",
            "BENCH_AGENT_PYTHON",
            "EIP_TEST_PYTHON_IMAGE",
        )
        if key in os.environ
    }
    env.update(
        RUST_EIP_BIN_DIR=str(TARGET),
        PYTHON_DOTENV_DISABLED="1",
        PYTHONPATH=os.pathsep.join(map(str, (ROOT, CRATES / "eip-workbench/host"))),
        PYTHONUNBUFFERED="1",
    )
    graph_python = env.get("BENCH_AGENT_PYTHON", sys.executable)
    subprocess.run(
        [
            graph_python,
            "-c",
            'import importlib.util; assert importlib.util.find_spec("open_webui"), "worker tests require a WebUI Python environment"',
        ],
        env=env,
        check=True,
    )

    def run(*args):
        print("\n" + " ".join(str(a) for a in args), flush=True)
        subprocess.run(args, cwd=ROOT, env=env, check=True)

    run("cargo", "build", *CARGO)
    run("cargo", "test", *CARGO)
    run(
        graph_python,
        CRATES / "visionnaire-chat/tests/usage_functions_contract.py",
        TARGET / "visionnaire-chat",
    )
    run(graph_python, CRATES / "eip-workbench/tests/upload_queue_contract.py")
    run(graph_python, CRATES / "eip-workbench/tests/standalone_http.py")
    run(graph_python, CRATES / "deployment-cli/tests/dev_site.py")
    scripts = [
        (CRATES / "deployment-cli/tests/identity_bundle.py",),
        (CRATES / "deployment-cli/tests/promotion_contract.py",),
        (WS / "tests/service_contracts.py",),
        (WS / "tests/composed_host.py",),
        (WS / "tests/native_only_stack.py",),
        (CRATES / "workflow-schema/tests/schema_contract.py",),
        (CRATES / "ai-usage/tests/admin_contract.py",),
        (
            CRATES / "management-api/tests/management_contract.py",
            TARGET / "management-api",
        ),
        (CRATES / "webui-identity/tests/http_contract.py", TARGET / "webui-identity"),
        (
            CRATES / "openwebui-listener/tests/company_ai_bridge.py",
            TARGET / "openwebui-listener",
            TARGET / "ai-gateway",
        ),
        (
            CRATES / "visionnaire-chat/tests/http_contract.py",
            TARGET / "visionnaire-chat",
            "--stack",
        ),
        (CRATES / "company-agent/tests/outbox_contract.py",),
        (CRATES / "company-agent/tests/mcp_model_contract.py",),
        (CRATES / "company-agent/tests/host_lifespan.py",),
        (CRATES / "company-agent/tests/nas_contract.py", TARGET / "company-agent-http"),
        (
            CRATES / "company-agent/tests/capacity_contract.py",
            TARGET / "company-agent-http",
        ),
        # The HTTP scenario shares authenticated sessions and isolated PostgreSQL
        # state across the manual, saved binding, status and calendar contracts.
        (CRATES / "eip-workbench/tests/manual_contract.py",),
        # Exercises both scheduler claims and automatic_task phases in one lease.
        (CRATES / "eip-workbench/tests/scheduler_contract.py",),
        (CRATES / "eip-workbench/tests/calendar_contract.py",),
        (CRATES / "eip-workbench/tests/dates_contract.py",),
        (CRATES / "eip-workbench/tests/reminders_contract.py",),
        (CRATES / "eip-workbench/tests/semantic_review_contract.py",),
        (CRATES / "eip-workbench/tests/analysis_registry_contract.py",),
        (CRATES / "eip-workbench/tests/group_pipeline_contract.py",),
        (CRATES / "eip-workbench/tests/journal_contract.py",),
        (CRATES / "eip-workbench/tests/receipts_contract.py",),
        (CRATES / "eip-workbench/tests/source_groups_contract.py",),
        (CRATES / "eip-workbench/tests/input_normalization_contract.py",),
        (
            CRATES / "eip-workbench/tests/native_runtime_contract.py",
            "--engine",
            "library",
        ),
        (CRATES / "eip-workbench/tests/native_runtime_contract.py", "--engine", "cli"),
        (CRATES / "eip-workbench/tests/model_transport_contract.py",),
        (CRATES / "document-workflow/tests/grounding_contract.py", "--library"),
        (CRATES / "document-workflow/tests/word_contract.py",),
    ]
    for script in scripts:
        run(sys.executable, *script)
    for script in [
        CRATES / "model-gateway/tests/postgres-contract.sh",
        CRATES / "company-agent/tests/postgres-contract.sh",
        CRATES / "document-workflow/tests/postgres-contract.sh",
        CRATES / "company-agent/tests/worker-contract.sh",
    ]:
        run("sh", script)
    run(
        "cargo",
        "test",
        "--locked",
        "--manifest-path",
        WS / "Cargo.toml",
        "-p",
        "document-workflow",
        "--test",
        "office",
        "--",
        "--ignored",
    )
    run("sh", CRATES / "company-agent/tests/worker-contract.sh", "--compiled-native")
    check_source_only_build(run)
    run(
        "cargo",
        "test",
        "--locked",
        "--workspace",
        "--no-default-features",
        "--manifest-path",
        WS / "Cargo.toml",
    )
    run(
        "cargo",
        "build",
        "--locked",
        "--workspace",
        "--no-default-features",
        "--release",
        "--manifest-path",
        WS / "Cargo.toml",
    )
    for scenario in ((), ("--bound-agent",), ("--upload-agent",), ("--office-agent",),
                     ("--statistics-agent",), ("--cad-agent",), ("--revision-agent",), ("--workbook-agent",), ("--report-agent",), ("--specialist-agent",),
                     ("--federation-agent",), ("--folder-agent",), ("--nas-slides-agent",),
                     ("--parallel-nas-agent",)):
        run(sys.executable, WS / "tests/native_only_stack.py", "--release", "--no-compat", *scenario)
    # Restore the debug Python extensions after per-crate tests select narrower features.
    run("cargo", "build", *CARGO)
    print("\nAll selected Rust, parity and integration tests passed.")


if __name__ == "__main__":
    main()
