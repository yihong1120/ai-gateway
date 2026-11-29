#!/bin/sh
set -eu
crate=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
repo=$(CDPATH= cd -- "$crate/../../.." && pwd)
scratch=$(mktemp -d)
pg=$(pg_config --bindir)
cleanup() {
    "$pg/pg_ctl" -D "$scratch/db" -m immediate stop >/dev/null 2>&1 || :
    rm -rf -- "$scratch"
}
trap cleanup EXIT
mkdir "$scratch/sock"
"$pg/initdb" -D "$scratch/db" -U fixture --auth-local=trust --auth-host=reject --encoding=UTF8 --no-locale >/dev/null
"$pg/pg_ctl" -D "$scratch/db" -l "$scratch/pg.log" -o "-c listen_addresses='' -k $scratch/sock -p 15432" -w start >/dev/null
export EIP_TEST_DSN="postgresql://fixture@localhost:15432/postgres?host=$scratch/sock"
export EIP_TEST_KEY="$scratch/key"
cd "$repo"
uv run --python 3.11 --no-project --isolated --with 'psycopg[binary]==3.3.4' --with cryptography python - <<'PY'
import hashlib, json
import os
from pathlib import Path
from cryptography.fernet import Fernet
import psycopg
from examples.official_document_workflow.infrastructure.storage.migrations import migrate
dsn=os.environ['EIP_TEST_DSN']
migrate(dsn, 'eip_contract')
key=Fernet.generate_key()
path=Path(os.environ['EIP_TEST_KEY'])
with path.open('xb') as stream:
    path.chmod(0o600)
    stream.write(key)
cipher=Fernet(key)
with psycopg.connect(dsn) as db:
    for id,owner,encrypted_owner,job,state in (
        ('first','alice','alice','j','stored'), ('deleted','alice','alice','j','deleted'),
        ('other','bob','bob','j','stored'), ('hidden','alice','alice','j','unknown'),
        ('mismatch','alice','bob','forged','stored'),
    ):
        receipt={'owner':encrypted_owner,'value':{'name':'公文.pdf','kind':'renamed_pdf','job':job,'source':'s','sha256':hashlib.sha256(b'document-data').hexdigest()}}
        token=cipher.encrypt(json.dumps(receipt,ensure_ascii=False).encode())
        db.execute('INSERT INTO eip_contract.clarification_outputs(id,owner,job_id,state,payload,updated) VALUES(%s,%s,%s,%s,%s,1)',(id,owner,job,state,token))
    db.execute("INSERT INTO eip_contract.document_analysis_results(scope,key,revision,state,payload,expires_at) VALUES ('s','k','document-analysis-v1','unknown',%s,'infinity')",(b'pending-start',))
PY
cargo test --manifest-path "$crate/Cargo.toml" -p document-workflow --features catalog --test catalog -- --ignored
uv run --python 3.11 --no-project --isolated --with 'psycopg[binary]==3.3.4' --with cryptography python - <<'PY'
import hashlib, json, os
from pathlib import Path
from cryptography.fernet import Fernet
import psycopg
with psycopg.connect(os.environ['EIP_TEST_DSN']) as db:
    payload=db.execute("SELECT payload FROM eip_contract.document_analysis_results WHERE scope='s' AND key='k'").fetchone()[0]
    digest=db.execute("SELECT previous_payload_sha256 FROM eip_contract.document_analysis_resolutions").fetchone()[0]
assert digest == hashlib.sha256(b'pending-start').hexdigest()
assert json.loads(Fernet(Path(os.environ['EIP_TEST_KEY']).read_bytes()).decrypt(bytes(payload))) == {
    "purpose":"shared-content-v1","scope":"s","key":"k","revision":"document-analysis-v1","kind":"failure","value":"producer_failed"
}
PY
cargo build --offline --manifest-path "$crate/Cargo.toml" --features catalog --bin document-continuation
EIP_DATABASE_URL="$EIP_TEST_DSN" EIP_AUTOMATION_KEY_FILE="$EIP_TEST_KEY" EIP_DB_SCHEMA=eip_contract uv run --python 3.11 --no-project --isolated --with 'psycopg[binary]==3.3.4' --with cryptography python "$crate/tests/continuations.py"
cargo test --offline --manifest-path "$crate/Cargo.toml" --features discovery --test discovery -- --ignored
