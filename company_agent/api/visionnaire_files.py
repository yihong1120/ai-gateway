"""Receive bounded uploads in the host's private file store without invoking a model."""
from __future__ import annotations

from pathlib import Path
from types import SimpleNamespace

from fastapi import HTTPException
from python_multipart.exceptions import MultipartParseError
from starlette.datastructures import UploadFile
from starlette.formparsers import MultiPartException
from starlette.formparsers import MultiPartParser

from company_agent.api.queue import SUPPORTED
from examples.shared.runtime.modules import ModuleReference

_host_uploads = ModuleReference('open_webui.routers.files')
MAX_FILE_BYTES = 20_000_000


class UploadTooLarge(MultiPartException):
    pass


async def save_attachment(request, user, chat_id):
    if request.headers.get('content-type', '').partition(';')[0].lower() != 'multipart/form-data':
        raise HTTPException(415, '請使用 multipart/form-data 上傳單一附件。')

    async def bounded_body():
        size = 0
        async for block in request.stream():
            size += len(block)
            if size > MAX_FILE_BYTES + 65536:  # Allow multipart headers as well as the file.
                raise UploadTooLarge('附件超過 20 MB。')
            yield block

    try:
        form = await MultiPartParser(request.headers, bounded_body(), max_files=1, max_fields=0).parse()
    except UploadTooLarge as exc:
        raise HTTPException(413, exc.message) from exc
    except (MultiPartException, MultipartParseError) as exc:
        raise HTTPException(400, '請使用 file 欄位上傳一個檔案。') from exc
    try:
        file = form.get('file')
        if not isinstance(file, UploadFile) or not file.filename or not file.size:
            raise HTTPException(422, '請上傳一個有名稱且非空白的附件。')
        if file.size > MAX_FILE_BYTES:
            raise HTTPException(413, '附件超過 20 MB。')
        if (
            Path(file.filename).suffix.lower() not in SUPPORTED or len(file.filename) > 255
            or any(c in '/\\' or not c.isprintable() for c in file.filename)
        ):
            raise HTTPException(422, '不支援的附件名稱或格式。')
        upload = _host_uploads.attribute('upload_file_handler')
        saved = await upload(
            request, file=file, metadata={'visionnaire_chat_id': chat_id}, process=False,
            user=SimpleNamespace(**user),
        )
        return {'id': saved.id, 'name': saved.filename, 'size': file.size}
    finally:
        await form.close()
