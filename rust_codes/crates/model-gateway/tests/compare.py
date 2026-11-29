"""Compare the Python and release Rust inference routes with local PostgreSQL and fixed responses."""

import argparse
import asyncio
import contextlib
import hashlib
import json
import math
import os
from pathlib import Path
import socket
import statistics
import subprocess
import sys
import tempfile
import time

import fastapi
import httpx
import psycopg

REPO = Path(__file__).resolve().parents[4]
MODEL = "gemini-fixture"
KEY = "sk-company-ai-benchmark-fixture"
PAYLOAD = {"model": MODEL, "messages": [{"role": "user", "content": "fixture"}]}
OUTPUT = {
    "choices": [{"index": 0, "message": {"role": "assistant", "content": "fixture"}}]
}


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def backend():
    app = fastapi.FastAPI()

    @app.post("/realms/test/protocol/openid-connect/token")
    def token():
        return {"access_token": "directory-token", "expires_in": 600}

    @app.get("/admin/realms/test/users/member")
    def user():
        return {"id": "member", "enabled": True}

    @app.get(
        "/admin/realms/test/users/member/role-mappings/clients/permissions/composite"
    )
    def roles():
        return [{"name": "staff"}]

    @app.post("/v1/chat/completions")
    async def chat(request: fastapi.Request):
        body = await request.json()
        assert request.headers["authorization"] == "Bearer " + KEY
        assert (
            body["user"]
            == body["metadata"]["user_id"]
            == body["litellm_metadata"]["user"]
            == "member"
        )
        return OUTPUT

    return app


def server(kind):
    import certifi
    import uvicorn

    if kind == "python":
        # Production httpx intentionally ignores proxy/SSL environment variables.
        # Trust the ephemeral test CA in this child only.
        certifi.where = lambda: os.environ["SSL_CERT_FILE"]
        from examples.company_ai_access.app import create_app

        app = create_app()
    else:
        app = backend()
    tls = (
        {
            "ssl_certfile": os.environ["FIXTURE_CERT"],
            "ssl_keyfile": os.environ["FIXTURE_KEY"],
        }
        if kind == "directory"
        else {}
    )
    uvicorn.run(
        app,
        host="127.0.0.1",
        port=int(sys.argv[3]),
        log_level="error",
        access_log=False,
        **tls,
    )


@contextlib.contextmanager
def process(args, env, output):
    with output.open("ab") as log:
        proc = subprocess.Popen(args, env=env, cwd=REPO, stdout=log, stderr=log)
        try:
            yield proc
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


def wait_port(port_num, proc):
    for _ in range(200):
        if proc.poll() is not None:
            raise RuntimeError(f"fixture process exited {proc.returncode}")
        try:
            with socket.create_connection(("127.0.0.1", port_num), timeout=0.2):
                return
        except OSError:
            time.sleep(0.025)
    raise RuntimeError("fixture listener did not start")


def certs(root):
    def openssl(*args):
        subprocess.run(
            ["openssl", *args],
            cwd=root,
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )

    openssl(
        "req",
        "-new",
        "-x509",
        "-nodes",
        "-newkey",
        "rsa:2048",
        "-days",
        "1",
        "-subj",
        "/CN=fixture CA",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-keyout",
        "ca.key",
        "-out",
        "ca.pem",
    )
    openssl(
        "req",
        "-new",
        "-nodes",
        "-newkey",
        "rsa:2048",
        "-subj",
        "/CN=localhost",
        "-keyout",
        "leaf.key",
        "-out",
        "leaf.csr",
    )
    (root / "extensions").write_text(
        "basicConstraints=critical,CA:FALSE\nsubjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n"
    )
    openssl(
        "x509",
        "-req",
        "-days",
        "1",
        "-in",
        "leaf.csr",
        "-CA",
        "ca.pem",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-extfile",
        "extensions",
        "-out",
        "leaf.pem",
    )


async def timed(port_num, count, concurrency):
    async with httpx.AsyncClient(
        trust_env=False,
        limits=httpx.Limits(
            max_connections=concurrency, max_keepalive_connections=concurrency
        ),
    ) as client:
        url = f"http://127.0.0.1:{port_num}/company-ai/v1/chat/completions"
        headers = {"Authorization": "Bearer " + KEY}

        async def request():
            begin = time.perf_counter()
            response = await client.post(url, json=PAYLOAD, headers=headers, timeout=30)
            assert response.status_code == 200 and response.json() == OUTPUT, (
                response.status_code,
                response.text,
            )
            return (time.perf_counter() - begin) * 1000

        await asyncio.gather(
            *(request() for _ in range(concurrency))
        )  # warm connections and membership cache
        remaining = iter(range(count))
        times = []

        async def worker():
            for _ in remaining:
                times.append(await request())

        begin = time.perf_counter()
        await asyncio.gather(*(worker() for _ in range(concurrency)))
        elapsed = time.perf_counter() - begin
    times.sort()
    return {
        "count": count,
        "requests_per_second": round(count / elapsed, 2),
        "p50_ms": round(statistics.median(times), 3),
        "p95_ms": round(times[math.ceil(0.95 * count) - 1], 3),
    }


def comparison(args):
    sys.path.insert(0, str(REPO))
    from examples.company_ai_access.storage.migrations import initialize

    with tempfile.TemporaryDirectory() as directory, contextlib.ExitStack() as stack:
        root = Path(directory)
        bindir = Path(
            subprocess.check_output(["pg_config", "--bindir"], text=True).strip()
        )
        sock = root / "socket"
        sock.mkdir()
        subprocess.run(
            [
                bindir / "initdb",
                "-D",
                root / "data",
                "-U",
                "fixture",
                "--auth-local=trust",
                "--auth-host=reject",
                "--encoding=UTF8",
                "--no-locale",
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        subprocess.run(
            [
                bindir / "pg_ctl",
                "-D",
                root / "data",
                "-l",
                root / "pg.log",
                "-o",
                f"-c listen_addresses='' -k {sock} -p 15432",
                "-w",
                "start",
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        stack.callback(
            subprocess.run,
            [bindir / "pg_ctl", "-D", root / "data", "-m", "immediate", "stop"],
            stdout=subprocess.DEVNULL,
        )
        dsn = f"postgresql://fixture@localhost:15432/postgres?host={sock}"
        schema = "company_ai_access_bench"
        certs(root)
        state = root / "state"
        state.mkdir(mode=0o700)
        initialize(dsn, schema, state / "access.key")
        expiry = int(time.time()) + 80 * 86400
        device = {
            "id": "fixture",
            "subject": "member",
            "key_hash": hashlib.sha256(KEY.encode()).hexdigest(),
            "status": "active",
            "expires_at": expiry,
            "hard_expires_at": expiry,
            "acked": True,
            "antigravity_models": [MODEL],
        }
        with psycopg.connect(dsn) as db:
            db.execute(
                "INSERT INTO company_ai_access_bench.records VALUES ('device','fixture','member',%s::jsonb)",
                (json.dumps(device),),
            )
        upstream, directory_port, ingress = port(), port(), port()
        env = {key: os.environ[key] for key in ["PATH", "HOME"] if key in os.environ}
        available_cpus = sorted(os.sched_getaffinity(0))
        service_cpus = available_cpus if args.all_cpus else available_cpus[-1:]
        cpu_list = ",".join(map(str, service_cpus))
        env.update(
            TOKIO_WORKER_THREADS=str(len(service_cpus)),
            PYTHON_DOTENV_DISABLED="1",
            PYTHONPATH=str(REPO),
            SSL_CERT_FILE=str(root / "ca.pem"),
            FIXTURE_CERT=str(root / "leaf.pem"),
            FIXTURE_KEY=str(root / "leaf.key"),
            AI_ACCESS_DATABASE_URL=dsn,
            AI_ACCESS_DB_SCHEMA=schema,
            AI_ACCESS_LITELLM_URL=f"http://127.0.0.1:{upstream}",
            AI_ACCESS_MASTER_KEY="fixture",
            AI_ACCESS_ORIGIN="https://fixture.invalid",
            AI_ACCESS_STATE_DIR=str(state),
            AI_ACCESS_MODELS=MODEL,
            AI_ACCESS_INFERENCE_CIDRS="127.0.0.1/32",
            AI_ACCESS_ISSUER=f"https://127.0.0.1:{directory_port}/realms/test",
            AI_ACCESS_ROLE_CLIENT_UUID="permissions",
            AI_ACCESS_REQUIRED_ROLES="staff",
            AI_ACCESS_DIRECTORY_CLIENT="fixture",
            AI_ACCESS_DIRECTORY_SECRET="fixture",
            AI_ACCESS_BRIDGE_KEY="x" * 48,
            AI_ACCESS_ENVIRONMENT="test",
            RUST_MODEL_GATEWAY_LISTEN=f"127.0.0.1:{ingress}",
        )

        def py(kind, p):
            return [sys.executable, __file__, "--serve", kind, str(p)]

        log = root / "runtime.log"
        try:
            for kind, p in [("directory", directory_port), ("upstream", upstream)]:
                wait_port(p, stack.enter_context(process(py(kind, p), env, log)))
            result = {
                "requests_per_round": args.requests,
                "concurrency": args.concurrency,
                "service_cpus": service_cpus,
                "rounds": [],
            }
            if len(service_cpus) == 1:
                result["service_cpu"] = service_cpus[0]
            for round_no in range(args.rounds):
                for language in (
                    ("rust", "python") if round_no % 2 else ("python", "rust")
                ):
                    with psycopg.connect(dsn) as db:
                        db.execute("TRUNCATE company_ai_access_bench.limits")
                    cmd = (
                        [args.rust_binary]
                        if language == "rust"
                        else py("python", ingress)
                    )
                    with process(
                        ["taskset", "--cpu-list", cpu_list, *cmd], env, log
                    ) as proc:
                        wait_port(ingress, proc)
                        sample = asyncio.run(
                            timed(ingress, args.requests, args.concurrency)
                        )
                    result["rounds"].append({"implementation": language, **sample})
            print(json.dumps(result, indent=2))
        except BaseException:
            print(log.read_text(), file=sys.stderr)
            raise


if __name__ == "__main__":
    if sys.argv[1:2] == ["--serve"]:
        server(sys.argv[2])
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("rust_binary", type=lambda s: Path(s).resolve(strict=True))
        parser.add_argument("--requests", type=int, default=128)
        parser.add_argument("--concurrency", type=int, default=8)
        parser.add_argument("--rounds", type=int, default=3)
        parser.add_argument(
            "--all-cpus", action="store_true",
            help="use all CPUs available to this process and one Tokio worker per CPU",
        )
        args = parser.parse_args()
        if (
            not 1 <= args.concurrency <= args.requests
            or args.requests + args.concurrency > 300
            or args.rounds < 1
        ):
            parser.error(
                "select positive counts and concurrency within the 300 requests/minute per-source quota"
            )
        comparison(args)
