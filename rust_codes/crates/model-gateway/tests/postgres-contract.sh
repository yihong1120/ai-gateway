#!/bin/sh
set -eu
crate_dir=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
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
export MODEL_GATEWAY_TEST_DSN="postgresql://fixture@localhost:15432/postgres?host=$scratch/socket"
cargo test --manifest-path "$crate_dir/Cargo.toml" -p model-gateway postgres_http_contract -- --ignored --nocapture
cargo build --manifest-path "$crate_dir/Cargo.toml" -p model-gateway
python3 "$crate_dir/tests/legacy-import.py" "$crate_dir/../../target/debug/model-gateway" "$MODEL_GATEWAY_TEST_DSN"
python3 "$crate_dir/tests/rollback.py" "$crate_dir/../../target/debug/model-gateway" "$MODEL_GATEWAY_TEST_DSN"
