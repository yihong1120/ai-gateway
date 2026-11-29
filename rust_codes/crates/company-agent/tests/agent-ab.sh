#!/bin/sh
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/../../../.." && pwd)
build_path=${CARGO_TARGET_DIR:-"$root/rust_codes/target"}
pgbin=$(pg_config --bindir)
scratch=$(mktemp -d)
cleanup() {
    "$pgbin/pg_ctl" -D "$scratch/data" -m immediate stop >/dev/null 2>&1 || :
    rm -rf -- "$scratch"
}
trap cleanup EXIT
cd "$root"
cargo build --manifest-path rust_codes/Cargo.toml --release -p company-agent --example bench_agent
mkdir "$scratch/socket"
"$pgbin/initdb" -D "$scratch/data" -U fixture --auth-local=trust --auth-host=reject --no-locale -E UTF8 >/dev/null
"$pgbin/pg_ctl" -D "$scratch/data" -l "$scratch/postgres.log" -o "-c listen_addresses='' -k $scratch/socket -p 15432" -w start >/dev/null
export COMPANY_AGENT_DATABASE_URL="postgresql://fixture@localhost:15432/postgres?host=$scratch/socket"
export COMPANY_AGENT_DB_SCHEMA=company_agent_benchmark LANGSMITH_TRACING=false LANGCHAIN_TRACING_V2=false
export PYTHONPATH="$root"
"${BENCH_AGENT_PYTHON:-python3}" "$here/agent_ab.py" --binary "$build_path/release/examples/bench_agent" "$@"
