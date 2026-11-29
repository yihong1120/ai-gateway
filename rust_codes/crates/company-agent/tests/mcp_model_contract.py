"""Run the paid MCP model relay against real v6/v12 PostgreSQL schemas."""

import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

WS = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(WS / "tests"))
from postgres_fixture import postgres

with postgres() as dsn, TemporaryDirectory() as scratch:
    env = dict(
        os.environ,
        DATABASE_URL=dsn,
        EIP_DATABASE_URL=dsn,
        COMPANY_AGENT_DATABASE_URL=dsn,
        EIP_DB_SCHEMA="eip",
        COMPANY_AGENT_DB_SCHEMA="company_agent",
        EIP_AUTOMATION_KEY_FILE=str(Path(scratch) / "eip.key"),
        COMPANY_MCP_ENABLED="true",
        COMPANY_MCP_CLIENTS="client",
        COMPANY_MCP_EIP_TRANSPORT_ACKNOWLEDGED="true",
    )
    for service in ("agent", "eip"):
        subprocess.run(
            [WS / "target/debug/workflow-schema", service, "upgrade"],
            env=env,
            check=True,
        )
    subprocess.run(
        [
            "cargo",
            "test",
            "--locked",
            "--all-features",
            "--manifest-path",
            WS / "Cargo.toml",
            "-p",
            "company-agent",
            "--bin",
            "company-agent-worker",
            "paid_mcp_operation_rechecks_current_confirmation_and_grant",
            "--",
            "--ignored",
        ],
        env=env,
        check=True,
    )
