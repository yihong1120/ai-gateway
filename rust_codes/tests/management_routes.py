"""Check HTTP method registration against the public router definitions without performing mutations."""

import ast
from pathlib import Path
import re

from browser_contracts import request


def exposed(module):
    tree = ast.parse(module.read_text())
    prefixes = {}
    for item in tree.body:
        if not isinstance(item, ast.Assign) or not isinstance(item.value, ast.Call):
            continue
        if (
            not isinstance(item.value.func, ast.Name)
            or item.value.func.id != "APIRouter"
        ):
            continue
        prefixes[item.targets[0].id] = next(
            (
                ast.literal_eval(k.value)
                for k in item.value.keywords
                if k.arg == "prefix"
            ),
            "",
        )
    for node in tree.body:
        for rule in getattr(node, "decorator_list", ()):
            if not isinstance(rule, ast.Call) or not isinstance(
                rule.func, ast.Attribute
            ):
                continue
            name = getattr(rule.func.value, "id", None)
            if name not in prefixes or not rule.args:
                continue
            method = rule.func.attr.upper()
            if method == "API_ROUTE":
                methods = next(
                    ast.literal_eval(k.value)
                    for k in rule.keywords
                    if k.arg == "methods"
                )
            elif method in {"GET", "POST", "PATCH", "PUT", "DELETE", "HEAD"}:
                methods = [method]
            else:
                continue
            path = prefixes[name] + ast.literal_eval(rule.args[0])
            for method in methods:
                yield path, method


def check(base):
    repo = Path(__file__).resolve().parents[2]
    files = [
        *(repo / "examples/identity/routers").glob("*.py"),
        *(repo / "examples/db_management/routers").glob("*.py"),
        repo / "examples/deployment/registry/router.py",
        repo / "examples/bff/router.py",
    ]
    routes = sorted({route for filename in files for route in exposed(filename)})
    assert routes, "no Python router definitions discovered"
    missing = []
    for route, method in routes:
        path = re.sub(r"\{[^}]+\}", "42", route)
        status, headers, _ = request(base, path, method="OPTIONS")
        allow = {m.strip() for m in headers.get("Allow", "").split(",")}
        if status != 405 or method not in allow:
            missing.append((method, route, status, sorted(allow)))
    assert not missing, missing
    print(
        f"Management router registration passed for {len(routes)} Python method/path pairs."
    )
