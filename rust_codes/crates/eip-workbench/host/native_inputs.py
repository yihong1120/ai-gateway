"""Resolve owned storage handles and keep prepared outputs alive for the processing request."""

import asyncio
from contextlib import ExitStack
import json
import os
from pathlib import Path
import sys
import tempfile
import unicodedata

from examples.official_document_workflow.domain.documents import (
    PreparedDocument,
    ProcessingError,
)
from examples.official_document_workflow.infrastructure.office import office_input


def collation_name(file):
    basename = Path(str(file.filename).replace("\\", "/")).name
    folded = unicodedata.normalize("NFKC", basename).casefold()
    if folded.isascii():
        return folded
    return "".join(str(unicodedata.decimal(c)) if c.isdecimal() else c for c in folded)


async def photo_pdf(engine, paths, output, valves):
    request = {
        "paths": [str(path) for path in paths],
        "destination": str(output),
        "max_bytes": valves.max_image_total_size_mb * 1024 * 1024,
        "max_file_pixels": valves.max_image_pixels_per_image,
        "max_total_pixels": valves.max_image_total_pixels,
        "max_pages": min(valves.max_image_count, valves.max_ocr_pages),
        "max_pdf_mb": None if valves.eip_large_sources else valves.max_pdf_size_mb,
    }
    # A running decoder may be inside native codec code. A separate process
    # can be reaped immediately, before its private directory is deleted.
    process = await asyncio.create_subprocess_exec(
        sys.executable,
        "-I",
        str(Path(__file__).with_name("native_photo_worker.py")),
        engine.__file__,
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL,
        env={
            k: os.environ[k]
            for k in ("PATH", "LANG", "LC_ALL", "LD_LIBRARY_PATH")
            if k in os.environ
        },
    )
    try:
        stdout, _ = await process.communicate(json.dumps(request).encode())
    finally:
        if process.returncode is None:
            try:
                process.kill()
            except ProcessLookupError:
                pass
            await process.wait()
    if process.returncode == 2:
        try:
            message = json.loads(stdout)
        except (ValueError, UnicodeError):
            message = None
        if isinstance(message, str) and message:
            raise ProcessingError(message)
    if process.returncode:
        raise ProcessingError(
            "有圖片無法辨識；請上傳原始 JPG、PNG、WebP、HEIC 或 HEIF 照片"
        )


async def office_pdf(service, path, file, dest):
    suffix = Path(file.filename).suffix.lower()
    if suffix not in office_input.OFFICE_SUFFIXES:
        suffix = office_input.OFFICE_CONTENT_TYPES[file.meta["content_type"].lower()]
    try:
        snapshot = await service.engine.snapshot_office(
            str(path),
            suffix,
            None
            if service.valves.eip_large_sources
            else service.valves.max_pdf_size_mb,
        )
    except ValueError as exc:
        raise ProcessingError(str(exc)) from exc
    cache = service.content_cache
    if cache is None:
        payload = await snapshot.convert()
    else:
        key = cache.key(
            office_input.CONVERSION_REVISION,
            snapshot.digest,
            suffix,
            office_input.OFFICE_IMAGE,
        )
        payload = await cache.aget_or_compute(
            key, snapshot.convert, validate=office_input._validate_pdf_bytes
        )
    office_input._validate_pdf_bytes(payload)
    await asyncio.to_thread(dest.write_bytes, payload)


async def prepare(service, kind, files):
    try:
        return await prepare_inputs(service, kind, files)
    except ProcessingError:
        raise
    except ValueError as exc:
        raise ProcessingError(str(exc)) from exc


async def prepare_inputs(service, kind, files):
    valves = service.valves
    limits = service.engine.DocumentInputLimits(
        valves.eip_large_sources,
        valves.max_pdf_size_mb,
        valves.max_pdf_pages,
        valves.max_batch_pdf_total_size_mb,
        valves.max_batch_pdf_total_pages,
    )
    with ExitStack() as cleanup:
        if kind == "images":
            paths = await service._get_local_image_paths(files)
            scratch = tempfile.TemporaryDirectory(
                prefix="openwebui-official-document-images-"
            )
            cleanup.callback(scratch.cleanup)
            output = Path(scratch.name) / "images.pdf"
            await photo_pdf(service.engine, paths, output, valves)
            await limits.pdf(output, 0, 0, 0, True)
            documents = [
                PreparedDocument(
                    kind="images",
                    source_files=files,
                    pdf_path=output,
                    image_count=len(files),
                    temporary_directory=scratch,
                )
            ]
        else:
            documents = []
            total_bytes = total_pages = 0
            for file in files:
                source = await service._get_local_document_path(file)
                size = source.stat().st_size

                limits.preflight(size, total_bytes)
                source_kind = service._source_file_kind(file)
                output, scratch = source, None
                if source_kind == "office":
                    scratch = tempfile.TemporaryDirectory(
                        prefix="openwebui-official-office-"
                    )
                    cleanup.callback(scratch.cleanup)
                    output = Path(scratch.name) / "document.pdf"
                    await office_pdf(service, source, file, output)
                total_bytes, total_pages = await limits.pdf(
                    output, size, total_bytes, total_pages, False
                )
                documents.append(
                    PreparedDocument(
                        kind=source_kind,
                        source_files=(file,),
                        pdf_path=output,
                        temporary_directory=scratch,
                        original_path=source,
                    )
                )
        cleanup.pop_all()
        return tuple(documents)
