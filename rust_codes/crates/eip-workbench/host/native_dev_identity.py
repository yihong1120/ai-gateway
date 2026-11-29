"""Apply the isolated site role policy to the provider data verified by Open WebUI."""

import importlib.util
import json
import os
from pathlib import Path

from fastapi import HTTPException


def install(app):
    library = Path(os.environ["RUST_EIP_BIN_DIR"]) / "libgateway_oidc.so"
    spec = importlib.util.spec_from_file_location("_gateway_webui_identity", library)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)

    async def dev_role(user, user_data, *, token_claims=None):
        role = module.webui_dev_role(
            json.dumps(user_data.get("dev_roles")),
            json.dumps((token_claims or {}).get("dev_roles")),
        )
        if role is None:
            raise HTTPException(403, "Keycloak DEV membership is required.")
        return role

    app.state.oauth_manager.get_user_role = dev_role
