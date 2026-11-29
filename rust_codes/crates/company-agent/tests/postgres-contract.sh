#!/bin/sh
set -eu
crate_dir=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
repo_dir=$(CDPATH= cd -- "$crate_dir/../../.." && pwd)
pg_bin=$(pg_config --bindir)
scratch=$(mktemp -d)
cleanup() {
    "$pg_bin/pg_ctl" -D "$scratch/data" -m immediate stop >/dev/null 2>&1 || :
    rm -rf -- "$scratch"
}
trap cleanup EXIT
mkdir "$scratch/socket"
"$pg_bin/initdb" -D "$scratch/data" -U fixture --auth-local=trust --auth-host=reject --no-locale -E UTF8 >/dev/null
"$pg_bin/pg_ctl" -D "$scratch/data" -l "$scratch/postgres.log" -o "-c listen_addresses='' -k $scratch/socket -p 15432" -w start >/dev/null
export COMPANY_AGENT_TEST_DSN="postgresql://fixture@localhost:15432/postgres?host=$scratch/socket"
cd "$repo_dir"
uv run --python 3.11 --no-project --isolated --with 'psycopg[binary]==3.3.4' python -c 'import os; from company_agent.runtime.migrations import migrate; migrate(os.environ["COMPANY_AGENT_TEST_DSN"],"company_agent_test"); from examples.official_document_workflow.infrastructure.storage.migrations import migrate as eip; eip(os.environ["COMPANY_AGENT_TEST_DSN"],"eip_test")'
cargo build --manifest-path "$crate_dir/Cargo.toml" -p company-mcp --bin company-mcp
export TEST_COMPANY_MCP_BINARY="$repo_dir/rust_codes/target/debug/company-mcp"
cargo test --manifest-path "$crate_dir/Cargo.toml" -p company-agent --bin company-agent-http postgres_http_contract -- --ignored
cargo test --manifest-path "$crate_dir/Cargo.toml" -p company-agent --bin company-agent-worker postgres_snapshot_orphan_sweep -- --ignored
cargo test --manifest-path "$crate_dir/Cargo.toml" -p company-agent --bin company-agent-worker postgres_bound_sources -- --ignored
cargo test --manifest-path "$crate_dir/Cargo.toml" -p company-agent --bin company-agent-worker postgres_owner_read_claims -- --ignored
cargo test --manifest-path "$crate_dir/Cargo.toml" -p company-mcp postgres_authority_contract -- --ignored
cargo test --manifest-path "$crate_dir/Cargo.toml" -p company-netask postgres_netask_contract -- --ignored
