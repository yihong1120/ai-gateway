"""Run real WebUI owner checks, a TLS OIDC fixture, PostgreSQL queue transactions and file handling."""

import base64
import concurrent.futures
import contextlib
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from uuid import UUID, uuid4, uuid5

import psycopg
from company_agent.runtime.migrations import migrate as agent_migrations
from examples.official_document_workflow.infrastructure.storage.migrations import (
    migrate as eip_migrations,
)


def b64(v):
    return base64.urlsafe_b64encode(v).decode().rstrip("=")


def openssl(path, *args):
    return subprocess.check_output(
        ["openssl", *args], cwd=path, stderr=subprocess.DEVNULL
    )


@contextlib.contextmanager
def realm(root):
    openssl(
        root,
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
        root,
        "req",
        "-new",
        "-nodes",
        "-newkey",
        "rsa:2048",
        "-subj",
        "/CN=fixture",
        "-keyout",
        "leaf.key",
        "-out",
        "leaf.csr",
    )
    (root / "extensions").write_text(
        "basicConstraints=CA:FALSE\nsubjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n"
    )
    openssl(
        root,
        "x509",
        "-req",
        "-in",
        "leaf.csr",
        "-CA",
        "ca.pem",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-days",
        "1",
        "-extfile",
        "extensions",
        "-out",
        "leaf.pem",
    )
    openssl(root, "genrsa", "-out", "sign.pem", "2048")
    modulus = (
        openssl(root, "rsa", "-in", "sign.pem", "-modulus", "-noout")
        .decode()
        .strip()
        .split("=", 1)[1]
    )
    keys = json.dumps(
        {
            "keys": [
                {
                    "kty": "RSA",
                    "kid": "k",
                    "use": "sig",
                    "alg": "RS256",
                    "e": "AQAB",
                    "n": b64(bytes.fromhex(modulus)),
                }
            ]
        }
    ).encode()

    class Issuer(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            assert self.path == "/realms/chat/protocol/openid-connect/certs"
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(keys)))
            self.end_headers()
            self.wfile.write(keys)

    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(root / "leaf.pem", root / "leaf.key")
    with ThreadingHTTPServer(("127.0.0.1", 0), Issuer) as server:
        server.socket = ctx.wrap_socket(server.socket, server_side=True)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        issuer = f"https://127.0.0.1:{server.server_port}/realms/chat"

        def token(sub, aud="visionnaire", typ="Bearer"):
            now = int(time.time())
            data = ".".join(
                b64(json.dumps(o).encode())
                for o in (
                    {"alg": "RS256", "kid": "k"},
                    {
                        "exp": now + 180,
                        "iat": now,
                        "iss": issuer,
                        "aud": aud,
                        "sub": sub,
                        "typ": typ,
                    },
                )
            )
            signature = subprocess.check_output(
                ["openssl", "dgst", "-sha256", "-sign", root / "sign.pem"],
                input=data.encode(),
            )
            return data + "." + b64(signature)

        try:
            yield issuer, token
        finally:
            server.shutdown()


def run(binary, storage="local", full_stack=False):
    from cloud_fixture import cloud

    pg = Path(subprocess.check_output(["pg_config", "--bindir"], text=True).strip())
    with tempfile.TemporaryDirectory() as temp, contextlib.ExitStack() as stack:
        root = Path(temp)
        sock = root / "sock"
        sock.mkdir()
        subprocess.run(
            [
                pg / "initdb",
                "-D",
                root / "db",
                "-U",
                "fixture",
                "--auth-local=trust",
                "--auth-host=reject",
                "--no-locale",
                "--encoding=UTF8",
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        subprocess.run(
            [
                pg / "pg_ctl",
                "-D",
                root / "db",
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
            [pg / "pg_ctl", "-D", root / "db", "-m", "immediate", "stop"],
            stdout=subprocess.DEVNULL,
        )
        dsn = f"postgresql://fixture@localhost:15432/postgres?host={sock}"
        agent_migrations(dsn, "company_agent")
        eip_migrations(dsn, "eip")
        db = stack.enter_context(psycopg.connect(dsn, autocommit=True))
        db.execute(Path(__file__).with_name("host.sql").read_text(), prepare=False)
        issuer, token = stack.enter_context(realm(root))
        with socket.socket() as alloc:
            alloc.bind(("127.0.0.1", 0))
            port = alloc.getsockname()[1]
        env = {
            "PATH": os.environ["PATH"],
            "HOME": temp,
            "DATA_DIR": str(root / "state"),
            "DATABASE_URL": dsn,
            "RUST_VISIONNAIRE_CHAT_LISTEN": f"127.0.0.1:{port}",
            "OPENID_PROVIDER_URL": issuer + "/.well-known/openid-configuration",
            "COMPANY_AGENT_VISIONNAIRE_AUDIENCE": "visionnaire",
            "SSL_CERT_FILE": str(root / "ca.pem"),
            "OPENAI_API_BASE_URLS": "http://127.0.0.1:1/v1",
            "OPENAI_API_KEYS": "synthetic-fixture-key",
            "ENABLE_OAUTH_PERSISTENT_CONFIG": "true",
        }
        env["RUST_AGENT_PIPE_SOCKET"] = str(root / "pipe.sock")
        if storage != "local":
            extra, objects, requests = stack.enter_context(cloud(root, storage))
            env.update(extra)
        (root / "state").mkdir(mode=0o700)
        proc = subprocess.Popen([binary], env=env, stdout=subprocess.DEVNULL)
        stack.callback(lambda: (proc.terminate(), proc.wait(timeout=5)))
        for _ in range(120):
            if proc.poll() is not None:
                raise RuntimeError("chat process exited")
            try:
                socket.create_connection(("127.0.0.1", port), timeout=0.15).close()
                break
            except OSError:
                time.sleep(0.025)
        base = f"http://127.0.0.1:{port}/api/visionnaire/chat/v1"

        def call(method, path, status, bearer=None, body=None, upload=None):
            headers = {}
            if bearer:
                headers["authorization"] = "Bearer " + bearer
            data = None
            if upload:
                name, payload = upload
                headers["content-type"] = "multipart/form-data; boundary=fixture"
                data = (
                    f'--fixture\r\nContent-Disposition: form-data; name="file"; filename="{name}"\r\nContent-Type: text/plain\r\n\r\n'.encode()
                    + payload
                    + b"\r\n--fixture--\r\n"
                )
            elif body is not None:
                headers["content-type"] = "application/json"
                data = json.dumps(body).encode()
            req = urllib.request.Request(base + path, data, headers, method=method)
            try:
                res = urllib.request.urlopen(req, timeout=8)
            except urllib.error.HTTPError as error:
                res = error
            with res:
                raw = res.read()
                assert res.status == status, (method, path, res.status, raw[:800])
                assert (
                    res.headers["cache-control"] == "no-store"
                    and res.headers["referrer-policy"] == "no-referrer"
                    and res.headers["x-content-type-options"] == "nosniff"
                )
                return (
                    json.loads(raw)
                    if res.headers.get_content_type() == "application/json"
                    else raw
                )

        alice, bob = token("subject-a"), token("subject-b")
        call("GET", "/chats", 401)
        call("GET", "/chats", 401, token("subject-a", aud="other"))
        call("GET", "/chats", 401, token("subject-a", typ="ID"))
        call("GET", "/chats", 403, token("pending"))
        db.execute("INSERT INTO config VALUES(%s,%s)", ("oauth.sub_claim", '"email"'))
        call("GET", "/chats", 503, alice)
        db.execute("DELETE FROM config")
        call("POST", "/chats", 403, bob, {})
        db.execute("DELETE FROM access_grant WHERE resource_id='base'")
        call("POST", "/chats", 403, alice, {})
        db.execute(
            "INSERT INTO access_grant VALUES('model','base','user','alice','read')"
        )
        room = call("POST", "/chats", 201, alice, {})["id"]
        path = "/chats/" + room
        assert call("GET", "/chats", 200, alice)["chats"][0]["id"] == room
        call("GET", path, 404, bob)
        call("POST", path + "/attachments", 415, alice, body={})
        call("POST", path + "/attachments", 422, alice, upload=("bad.exe", b"x"))
        file = call(
            "POST",
            path + "/attachments",
            201,
            alice,
            upload=("sample.txt", b"owned content"),
        )
        other = call("POST", "/chats", 201, alice, {"title": "other"})["id"]
        body = {
            "request_id": str(uuid4()),
            "content": "原樣 foo,:",
            "attachment_ids": [file["id"]],
        }
        call("POST", "/chats/" + other + "/messages", 404, alice, body)
        with concurrent.futures.ThreadPoolExecutor(max_workers=3) as workers:
            receipts = list(
                workers.map(
                    lambda _: call("POST", path + "/messages", 202, alice, body),
                    range(3),
                )
            )
        assert receipts.count(receipts[0]) == 3
        msg = receipts[0]
        assert msg["assistant_message_id"] == str(
            uuid5(UUID(room), "assistant/" + body["request_id"])
        )
        jid = msg["job_id"]
        got = db.execute(
            "SELECT payload,request_hash,subject,owner FROM company_agent.web_jobs WHERE id=%s",
            (jid,),
        ).fetchone()
        assert got[2:] == ("subject-a", "alice")
        payload = json.loads(got[0])
        expected = hashlib.sha256(
            json.dumps(
                [
                    body["content"],
                    [],
                    [],
                    [["sample.txt", hashlib.sha256(b"owned content").hexdigest()]],
                ],
                ensure_ascii=False,
            ).encode()
        ).hexdigest()
        assert (
            got[1] == expected
            and (
                root
                / "state"
                / "company_agent_sources"
                / jid
                / payload["manifest"][0]["path"]
            ).read_bytes()
            == b"owned content"
        )
        call("POST", path + "/messages", 409, alice, {**body, "content": "conflicting"})
        call(
            "POST",
            path + "/messages",
            409,
            alice,
            {"request_id": str(uuid4()), "content": "still pending"},
        )
        detail = call("GET", path, 200, alice)
        assert (
            detail["messages"][0]["attachment_ids"] == [file["id"]]
            and detail["messages"][1]["job_id"] == jid
            and detail["title"] == body["content"]
        )
        assert call("GET", "/jobs/" + jid, 200, alice)["status"] == "queued"
        call("GET", "/jobs/" + jid, 404, bob)
        call("POST", "/jobs/" + jid + "/cancel", 404, bob)
        assert (
            call("POST", "/jobs/" + jid + "/cancel", 200, alice)["status"]
            == "cancelled"
        )
        # Seed a terminal engine result and its byte-verified artifact like a worker.
        artifact = str(uuid4())
        db.execute(
            "INSERT INTO company_agent.jobs(id,owner,result) VALUES(%s,%s,%s)",
            ("engine", "alice", json.dumps({"answer": "fixture result"})),
        )
        db.execute(
            "UPDATE company_agent.web_jobs SET engine_job='engine',status='done' WHERE id=%s",
            (jid,),
        )
        db.execute(
            "INSERT INTO company_agent.artifacts(id,job,owner,name,sha,data) VALUES(%s,%s,%s,%s,%s,%s)",
            (
                artifact,
                "engine",
                "alice",
                "hello.txt",
                hashlib.sha256(b"answer").hexdigest(),
                b"answer",
            ),
        )
        assert (
            call("GET", "/jobs/" + jid, 200, alice)["files"][0]["url"]
            == "/bff/chat/v1/artifacts/" + artifact
        )
        assert call("GET", "/artifacts/" + artifact, 200, alice) == b"answer"
        call("GET", "/artifacts/" + artifact, 404, bob)
        db.execute("UPDATE chat SET archived=true WHERE id=%s", (room,))
        call("GET", "/jobs/" + jid, 404, alice)
        call("GET", "/artifacts/" + artifact, 404, alice)
        if storage == "local":
            room2 = call("POST", "/chats", 201, alice, {})["id"]
            p2 = "/chats/" + room2
            f2 = call(
                "POST", p2 + "/attachments", 201, alice, upload=("case.md", b"first!")
            )
            disk = db.execute(
                "SELECT path FROM file WHERE id=%s", (f2["id"],)
            ).fetchone()[0]
            Path(disk).write_bytes(b"alter!")
            call(
                "POST",
                p2 + "/messages",
                409,
                alice,
                {
                    "request_id": str(uuid4()),
                    "content": "read",
                    "attachment_ids": [f2["id"]],
                },
            )
        else:
            assert requests and set(method for method, _ in requests) == {
                "PUT",
                "GET",
            }, requests
            original = db.execute(
                "SELECT path FROM file WHERE id=%s", (file["id"],)
            ).fetchone()[0]
            prefix = {
                "s3": "s3://fixture/team/",
                "gcs": "gs://fixture/",
                "azure": env.get("AZURE_STORAGE_ENDPOINT", "") + "/fixture/",
            }[storage]
            assert original.startswith(prefix) and file["id"] in original
            # Check a new submission with a same-length object modification and an unrelated object ID in a persisted URI.
            room2 = call("POST", "/chats", 201, alice, {})["id"]
            p2 = "/chats/" + room2
            f2 = call(
                "POST", p2 + "/attachments", 201, alice, upload=("case.md", b"first!")
            )
            obj = next(k for k in objects if f2["id"] in k)
            objects[obj] = b"alter!"
            call(
                "POST",
                p2 + "/messages",
                409,
                alice,
                {
                    "request_id": str(uuid4()),
                    "content": "read",
                    "attachment_ids": [f2["id"]],
                },
            )
            db.execute("UPDATE file SET path=%s WHERE id=%s", (original, f2["id"]))
            before = len(requests)
            call(
                "POST",
                p2 + "/messages",
                409,
                alice,
                {
                    "request_id": str(uuid4()),
                    "content": "again",
                    "attachment_ids": [f2["id"]],
                },
            )
            assert len(requests) == before
        from webui_pipe_contract import exercise

        exercise(root, db, env, file["id"], storage)
        if full_stack and storage == "local":
            from worker_roundtrip import exercise as roundtrip

            roundtrip(binary.parent, db, root, env, token)
        print(
            storage,
            "Visionnaire OIDC, owner/model ACL, rooms, attachment, idempotent queue, jobs, cancellation and artifact contracts passed",
        )


if __name__ == "__main__":
    for provider in [arg for arg in sys.argv[2:] if arg != "--stack"] or [
        "local",
        "s3",
        "gcs",
        "azure",
    ]:
        run(Path(sys.argv[1]).resolve(strict=True), provider, "--stack" in sys.argv[2:])
