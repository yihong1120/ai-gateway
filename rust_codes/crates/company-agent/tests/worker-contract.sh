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
build_profile=debug
if [ "${1:-}" = "--compiled-native" ]; then
    cargo build --manifest-path rust_codes/Cargo.toml --locked --release --no-default-features -p company-agent --bin company-agent-worker
    build_profile=release
elif [ "${1:-}" = "--benchmark" ] || [ "${1:-}" = "--benchmark-roles" ] || [ "${1:-}" = "--parallel" ] || [ "${1:-}" = "--release" ]; then
    cargo build --manifest-path rust_codes/Cargo.toml --release -p company-agent --bin company-agent-worker
    build_profile=release
else
    cargo build --manifest-path rust_codes/Cargo.toml -p company-agent --bin company-agent-worker
fi
export WORKER_BENCH_BUILD="$build_profile"
mkdir -p "$scratch/socket" "$scratch/frontend/static" "$scratch/static"
export FRONTEND_BUILD_DIR="$scratch/frontend" STATIC_DIR="$scratch/static"
"$pgbin/initdb" -D "$scratch/data" -U fixture --auth-local=trust --auth-host=reject --no-locale -E UTF8 >/dev/null
"$pgbin/pg_ctl" -D "$scratch/data" -l "$scratch/postgres.log" -o "-c listen_addresses='' -k $scratch/socket -p 15432" -w start >/dev/null
export COMPANY_AGENT_DATABASE_URL="postgresql://fixture@localhost:15432/postgres?host=$scratch/socket"
export COMPANY_AGENT_DB_SCHEMA=company_agent_worker EIP_DATABASE_URL="$COMPANY_AGENT_DATABASE_URL" EIP_DB_SCHEMA=eip_worker
export DATA_DIR="$scratch/webui" DATABASE_URL="$COMPANY_AGENT_DATABASE_URL" EIP_AUTOMATION_KEY_FILE="$scratch/eip.key" COMPANY_AGENT_CONFIG="$scratch/company.json"
export PYTHONPATH="$root" COMPANY_AGENT_MODEL=fixture-worker OPENAI_API_KEYS=synthetic-worker
export WEBUI_SECRET_KEY=disposable-worker-contract LANGSMITH_TRACING=false LANGCHAIN_TRACING_V2=false HF_HUB_OFFLINE=1 OFFLINE_MODE=true
x="${BENCH_AGENT_PYTHON:-python3}"
cp -- "$build_path/$build_profile/company-agent-worker" "$scratch/company-agent-worker"
"$x" "$here/worker_contract.py" "$scratch/company-agent-worker" "$@"
