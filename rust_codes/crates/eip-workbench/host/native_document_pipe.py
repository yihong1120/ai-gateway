"""Use the native document processor for the installed stock WebUI Pipe."""

from contextlib import contextmanager
from functools import wraps
from types import SimpleNamespace
from importlib.resources import files


def stock_content():
    return (
        files("examples.openwebui.functions")
        .joinpath("official_document_processor_pipe.py")
        .read_text()
        .strip()
    )


def install_background():
    from examples.official_document_workflow.application import background_upload

    original = background_upload.pipe_module
    if getattr(original, "_native_document_pipe", False):
        return
    stock = stock_content()

    @contextmanager
    def acquire(content):
        if content.strip() == stock:
            from official_document_processor_pipe import Pipe

            yield SimpleNamespace(Pipe=Pipe)
        else:
            with original(content) as module:
                yield module

    acquire._native_document_pipe = True
    background_upload.pipe_module = acquire


def install():
    install_background()
    from open_webui import functions
    from open_webui.utils.plugin import get_function_contents_cache, get_functions_cache

    original = functions.get_function_module_from_cache
    if getattr(original, "_native_document_pipe", False):
        return
    stock = stock_content()

    @wraps(original)
    async def load(request, function_id, *args, **kwargs):
        instance, kind, metadata = await original(request, function_id, *args, **kwargs)
        if function_id == "official_document_processor":
            from official_document_processor_pipe import Pipe

            current = get_function_contents_cache(request).get(function_id)
            if (
                isinstance(current, str)
                and current.strip() == stock
                and not isinstance(instance, Pipe)
            ):
                # Let WebUI own reloading, valve validation and per-chat clones.
                # Preserve a customized Function installed under the same identifier.
                instance = Pipe()
                get_functions_cache(request)[function_id] = instance
        return instance, kind, metadata

    load._native_document_pipe = True
    functions.get_function_module_from_cache = load
