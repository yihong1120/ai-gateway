"""Launch the external WebUI runtime on the loopback port behind the Rust listener."""

import os
from pathlib import Path

import uvicorn


def main():
    import open_webui

    # Match the production launcher's data directory and existing signing key.
    os.environ["FROM_INIT_PY"] = "true"
    if not os.getenv("WEBUI_SECRET_KEY"):
        key = Path.cwd() / ".webui_secret_key"
        if not key.is_file():
            raise RuntimeError(
                "Set WEBUI_SECRET_KEY or restore the existing WebUI signing key."
            )
        os.environ["WEBUI_SECRET_KEY"] = key.read_text()
    if not os.getenv("DATA_DIR"):
        os.environ["DATA_DIR"] = str(
            Path(open_webui.__file__).resolve().parent / "data"
        )
    uvicorn.run(
        "eip_workbench_host:create_app",
        factory=True,
        host="127.0.0.1",
        port=int(os.environ["RUST_WEBUI_HOST_PORT"]),
        workers=1,
        forwarded_allow_ips="127.0.0.1",
        ws_per_message_deflate=os.getenv(
            "UVICORN_WS_PER_MESSAGE_DEFLATE", "true"
        ).lower()
        == "true",
    )


if __name__ == "__main__":
    main()
