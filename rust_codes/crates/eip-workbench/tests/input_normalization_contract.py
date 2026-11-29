"""Compare native photo pages with the stock encoder and exercise isolated Office via the real Pipe."""

import asyncio
from contextlib import ExitStack
import hashlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import time
from types import SimpleNamespace
from unittest.mock import patch
import zipfile

import pymupdf
from PIL import Image, ImageChops, ImageDraw, ImageStat
from pillow_heif import register_heif_opener

workspace = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(workspace.parent), str(workspace / "crates/eip-workbench/host")]
os.environ.setdefault("RUST_EIP_BIN_DIR", str(workspace / "target/debug"))
from tests.eip_webui import load_application_modules

load_application_modules()
from tests.test_official_document_processor_pipe import PendingClarificationStore
from tests.test_eip_office_input import docx_bytes, odt_bytes
from tests.test_official_office_uploads import pdf_bytes
from examples.official_document_workflow.services import sources
from examples.official_document_workflow.infrastructure.office import office_input
from official_document_processor_pipe import Pipe
from native_document_runtime import shared_engine
from native_inputs import collation_name


class Inputs:
    def __init__(self, root):
        self.root = root
        self.files = {}

    def add(self, name, data, *, mime="", owner="alice"):
        key = f"input-{len(self.files) + 1}"
        path = self.root / key
        path.write_bytes(data)
        self.files[key] = SimpleNamespace(
            id=key,
            user_id=owner,
            path=str(path),
            filename=name,
            meta={"content_type": mime},
        )
        return key

    async def get(self, key, owner):
        f = self.files.get(key)
        return f if f and f.user_id == owner else None

    def attachments(self, *ids):
        return [{"id": i} for i in ids]


def photo(kind, orientation=1, alpha=False):
    im = Image.new("RGBA", (88, 52), "white")
    draw = ImageDraw.Draw(im)
    for coord, color in [
        ((0, 0, 43, 25), (245, 10, 0, 255)),
        ((44, 0, 87, 25), (20, 210, 40, 255)),
        ((0, 26, 43, 51), (10, 30, 240, 255)),
        ((44, 26, 87, 51), (55, 10, 100, 0 if alpha else 255)),
    ]:
        draw.rectangle(coord, fill=color)
    output = io.BytesIO()
    exif = Image.Exif()
    exif[274] = orientation
    if kind in ("JPEG", "HEIF"):
        im = im.convert("RGB")
    im.save(output, format=kind, exif=exif)
    return output.getvalue()


async def rejects(coro, message):
    try:
        await coro
    except ValueError as exc:
        assert message in str(exc), (message, str(exc))
    else:
        raise AssertionError("invalid source was accepted")


async def photos(root, inputs, pipe):
    register_heif_opener()
    ids = [inputs.add(f"第{i:02}頁.jpg", photo("JPEG", i)) for i in range(1, 9)]
    ids += [
        inputs.add("第９頁.png", photo("PNG", 5, True)),
        inputs.add("第١٠頁.webp", photo("WEBP", 8, True)),
        inputs.add("第11頁.heic", photo("HEIF", 6)),
    ]
    gray = Image.new("I;16", (88, 52), 256)
    ImageDraw.Draw(gray).rectangle((0, 0, 43, 25), fill=64)
    out = io.BytesIO()
    gray.save(out, "PNG")
    ids.append(inputs.add("第12頁.png", out.getvalue()))
    raw = [inputs.files[key] for key in reversed(ids)]
    names = [
        SimpleNamespace(filename=n)
        for n in (
            "X.JPG",
            "x.JPG",
            "path\\Straße３.JPG",
            "STRASSE3.jpg",
            "٠2.jpeg",
            "3.jpeg",
            ".1.jpg",
            "00A",
            "a⁹",
            "a10",
        )
    ]
    assert sorted(names, key=pipe._natural_image_filename_key) == [
        names[i]
        for i in shared_engine().natural_source_order(
            [collation_name(f) for f in names]
        )
    ]
    pipe.valves.max_image_count = pipe.valves.max_ocr_pages = 20
    expected = sorted(raw, key=pipe._natural_image_filename_key)
    stock = root / "stock.pdf"
    sources.DocumentSources._images_to_pdf(
        pipe.sources, tuple(Path(f.path) for f in expected), stock
    )
    before = {f.path: Path(f.path).read_bytes() for f in raw}
    native = (
        await pipe._prepare_source_documents(
            inputs.attachments(*reversed(ids)), "alice"
        )
    )[0]
    assert list(native.source_files) == expected and native.image_count == 12
    try:
        with pymupdf.open(stock) as a, pymupdf.open(native.pdf_path) as b:
            assert len(a) == len(b) == 12
            for index, (p, q) in enumerate(zip(a, b, strict=True)):
                assert max(abs(x - y) for x, y in zip(p.rect, q.rect)) < 0.001, (
                    index,
                    p.rect,
                    q.rect,
                )

                def raster(page):
                    pix = page.get_pixmap(
                        matrix=pymupdf.Matrix(150 / 72, 150 / 72), alpha=False
                    )
                    return Image.frombytes("RGB", (pix.width, pix.height), pix.samples)

                reference, actual = raster(p), raster(q)
                assert reference.size == actual.size
                diff = ImageStat.Stat(ImageChops.difference(reference, actual)).mean
                assert max(diff) < 8, (index, diff)
                for x, y in ((0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)):
                    pos = (int(actual.width * x), int(actual.height * y))
                    assert (
                        max(
                            abs(v - w)
                            for v, w in zip(
                                reference.getpixel(pos), actual.getpixel(pos)
                            )
                        )
                        < 25
                    )
    finally:
        native.cleanup()
    assert not native.pdf_path.exists()
    assert all(Path(p).read_bytes() == b for p, b in before.items())

    from examples.official_document_workflow.domain.documents import ProcessingError

    seen = []

    async def prepared_chat(self, prepared_source, user_id, **kwargs):
        assert (
            user_id == "alice"
            and prepared_source.kind == "images"
            and prepared_source.source_file.id == ids[0]
        )
        with pymupdf.open(prepared_source.pdf_path) as photo_doc:
            assert photo_doc.page_count == 2
        seen.append(prepared_source.pdf_path)
        raise ProcessingError("已讀取兩張測試照片")

    with patch.object(Pipe, "_process_prepared_document", prepared_chat):
        answer = await pipe.pipe(
            {"messages": []},
            __user__={"id": "alice"},
            __files__=inputs.attachments(ids[2], ids[0]),
        )
        assert (
            "已讀取兩張測試照片" in answer and len(seen) == 1 and not seen[0].exists()
        )
    for fmt, name in (
        ("PNG", "animated.png"),
        ("WEBP", "animated.webp"),
        ("HEIF", "animated.heic"),
    ):
        out = io.BytesIO()
        Image.new("RGB", (60, 40), "red").save(
            out,
            format=fmt,
            save_all=True,
            append_images=[Image.new("RGB", (60, 40), "blue")],
            duration=100,
        )
        aid = inputs.add(name, out.getvalue())
        await rejects(
            pipe._prepare_source_documents(inputs.attachments(aid), "alice"),
            "不支援動畫",
        )
    pipe.valves.max_image_count = 1
    await rejects(
        pipe._prepare_source_documents(inputs.attachments(*ids[:2]), "alice"),
        "一次最多處理 1 張圖片",
    )
    pipe.valves.max_image_count = 20
    padded = inputs.add("large-input.jpg", photo("JPEG") + b" " * (1024 * 1024))
    pipe.valves.max_image_total_size_mb = 1
    await rejects(
        pipe._prepare_source_documents(inputs.attachments(padded), "alice"),
        "圖片合計超過 1 MB",
    )
    pipe.valves.max_image_total_size_mb = 30
    unsupported = io.BytesIO()
    Image.new("RGB", (24, 24), "blue").save(unsupported, "GIF")
    gif = inputs.add("not-a-png.png", unsupported.getvalue())
    await rejects(
        pipe._prepare_source_documents(inputs.attachments(gif), "alice"),
        "圖片格式不支援",
    )
    wrong = inputs.add("image.png", b"not a picture")
    await rejects(
        pipe._prepare_source_documents(inputs.attachments(wrong), "alice"), "無法辨識"
    )
    denied = inputs.add("other.png", photo("PNG"), owner="bob")
    await rejects(
        pipe._prepare_source_documents(inputs.attachments(denied), "alice"), "自己上傳"
    )
    out = io.BytesIO()
    Image.new("RGB", (1100, 1000), "#808080").save(out, "PNG")
    big = inputs.add("large.png", out.getvalue())
    pipe.valves.max_image_pixels_per_image = 1_000_000
    await rejects(
        pipe._prepare_source_documents(inputs.attachments(big), "alice"),
        "單張圖片超過 1,000,000",
    )
    pipe.valves.max_image_pixels_per_image = 2_000_000
    pipe.valves.max_image_total_pixels = 1_000_000
    await rejects(
        pipe._prepare_source_documents(inputs.attachments(big), "alice"),
        "圖片合計超過 1,000,000",
    )
    pipe.valves.max_image_total_pixels = 80_000_000
    started = asyncio.Event()
    procs = []
    spawn = asyncio.create_subprocess_exec

    async def observe(*args, **kwargs):
        p = await spawn(*args, **kwargs)
        procs.append(p)
        started.set()
        return p

    with patch("native_inputs.asyncio.create_subprocess_exec", side_effect=observe):
        task = asyncio.create_task(
            pipe._prepare_source_documents(inputs.attachments(big), "alice")
        )
        await asyncio.wait_for(started.wait(), 3)
        task.cancel()
        try:
            await asyncio.wait_for(task, 2)
        except asyncio.CancelledError:
            pass
        else:
            raise AssertionError("image cancellation lost")
        assert procs[0].returncode is not None
    print(
        "Native 12-page JPEG/PNG/WebP/HEIF PDF matched stock raster colors, orientations, dimensions, natural order and white transparency; animated, unauthorized and over-budget inputs were rejected; codec child was reaped."
    )


class Cache:
    def __init__(self):
        self.values = {}
        self.writes = 0

    def key(self, *parts):
        return tuple(parts)

    async def aget_or_compute(self, key, factory, validate):
        if key not in self.values:
            self.values[key] = await factory()
            self.writes += 1
        validate(self.values[key])
        return self.values[key]


def valid_odt():
    data = io.BytesIO()
    with zipfile.ZipFile(data, "w") as archive:
        archive.writestr("mimetype", "application/vnd.oasis.opendocument.text")
        archive.writestr(
            "content.xml",
            """<?xml version="1.0" encoding="utf-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
 xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" office:version="1.2">
 <office:body><office:text><text:p>Open Document source fixture.</text:p></office:text></office:body>
</office:document-content>""",
        )
        archive.writestr(
            "META-INF/manifest.xml",
            """<?xml version="1.0" encoding="utf-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2">
<manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.text"/>
<manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/>
</manifest:manifest>""",
        )
    return data.getvalue()


async def office(root, inputs, pipe):
    doc = docx_bytes()
    odt = inputs.add(
        "odt-file", valid_odt(), mime="application/vnd.oasis.opendocument.text"
    )
    docx = inputs.add(
        "無副檔名",
        doc,
        mime="application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    )
    old = inputs.add("old.DOC", rb"{\rtf1\ansi Private Office attachment fixture.}")
    unchanged = inputs.add("scan.PDF", pdf_bytes())
    original = {
        f.path: Path(f.path).read_bytes()
        for f in [inputs.files[i] for i in (old, docx, odt, unchanged)]
    }
    pipe.valves.document_analysis_cache_enabled = True
    cache = Cache()
    pipe.content_cache = cache
    with patch.object(
        office_input,
        "to_pdf",
        side_effect=AssertionError("host Office converter called"),
    ):
        results = await pipe._prepare_source_documents(
            inputs.attachments(docx, unchanged, old, odt), "alice"
        )
        try:
            files = {r.source_file.id: r for r in results}
            with pymupdf.open(files[docx].pdf_path) as pdf:
                assert "Editable Word attachment" in "".join(p.get_text() for p in pdf)
            with pymupdf.open(files[odt].pdf_path) as pdf:
                assert "Open Document source fixture." in "".join(
                    p.get_text() for p in pdf
                )
            with pymupdf.open(files[old].pdf_path) as pdf:
                assert "Private Office attachment" in "".join(p.get_text() for p in pdf)
            assert (
                files[unchanged].is_original_pdf
                and str(files[unchanged].pdf_path) == inputs.files[unchanged].path
            )
        finally:
            for item in results:
                item.cleanup()
        assert cache.writes == 3
        other = inputs.add("duplicate.docx", doc, owner="bob")
        replay = (
            await pipe._prepare_source_documents(inputs.attachments(other), "bob")
        )[0]
        assert replay.source_file.user_id == "bob" and cache.writes == 3
        replay.cleanup()
        assert (
            office_input.CONVERSION_REVISION,
            hashlib.sha256(doc).hexdigest(),
            ".docx",
            office_input.OFFICE_IMAGE,
        ) in cache.values
        bad = inputs.add("macro.odt", odt_bytes(extra=("Basic/code.xml",)))
        await rejects(
            pipe._prepare_source_documents(inputs.attachments(old, bad), "alice"),
            "包含不支援的巨集",
        )
        assert cache.writes == 3

    async def accept(pipe, owner, prepared, *args):
        assert owner == "alice" and [f.source_file.id for f in prepared] == [docx]
        assert prepared[0].kind == "office" and prepared[0].pdf_path.is_file()
        return "原生轉檔已進入公文分組"

    with patch(
        "examples.official_document_workflow.application.upload_batch.process_uploads",
        side_effect=accept,
    ):
        assert (
            await pipe.pipe(
                {"messages": []},
                __user__={"id": "alice"},
                __files__=inputs.attachments(docx),
            )
            == "原生轉檔已進入公文分組"
        )
    assert all(Path(p).read_bytes() == b for p, b in original.items())
    assert not list(root.glob("openwebui-official-office-*"))
    multiple = inputs.add("two.pdf", pdf_bytes(2))
    for cap, ids, expected in [
        ("max_pdf_pages", [multiple], "PDF 有 2 頁"),
        (
            "max_batch_pdf_total_pages",
            [unchanged, multiple],
            "文件轉 PDF 後合計有 3 頁",
        ),
    ]:
        old_limit = getattr(pipe.valves, cap)
        setattr(pipe.valves, cap, 1)
        try:
            await rejects(
                pipe._prepare_source_documents(inputs.attachments(*ids), "alice"),
                expected,
            )
        finally:
            setattr(pipe.valves, cap, old_limit)
    padded = inputs.add("padded.pdf", pdf_bytes() + b" " * (700 * 1024))
    padded2 = inputs.add("other.pdf", pdf_bytes() + b" " * (700 * 1024))
    pipe.valves.max_batch_pdf_total_size_mb = 1
    await rejects(
        pipe._prepare_source_documents(inputs.attachments(padded, padded2), "alice"),
        "文件合計超過 1 MB",
    )
    pipe.valves.max_batch_pdf_total_size_mb = 90
    too_big = inputs.add("large.doc", rb"{\rtf1" + b" " * (1024 * 1024) + b"}")
    pipe.valves.max_pdf_size_mb = 1
    await rejects(
        pipe._prepare_source_documents(inputs.attachments(too_big), "alice"),
        "文件超過 1 MB",
    )
    pipe.valves.max_pdf_size_mb = 30
    assert all(Path(f.path).exists() for f in inputs.files.values())
    # The fixed Docker command is observed by a sleeping child. Cancelling
    # the actual PyO3 awaitable must kill that child and request container removal.
    fake = root / "commands"
    fake.mkdir()
    command = fake / "docker"
    started = root / "office-started"
    removed = root / "office-removed"
    command.write_text(
        f'#!{sys.executable}\nimport json,os,pathlib,sys,time\nif sys.argv[1]=="run":\n pathlib.Path({str(started)!r}).write_text(json.dumps([os.getpid(),sys.argv]))\n time.sleep(20)\nelif sys.argv[1]=="rm":\n pathlib.Path({str(removed)!r}).write_text(sys.argv[-1])\n'
    )
    command.chmod(0o700)
    pipe.valves.document_analysis_cache_enabled = False
    with patch.dict(os.environ, {"PATH": str(fake) + os.pathsep + os.environ["PATH"]}):
        task = asyncio.create_task(
            pipe._prepare_source_documents(inputs.attachments(old), "alice")
        )
        for _ in range(200):
            if started.exists():
                break
            await asyncio.sleep(0.02)
        assert started.exists()
        pid, args = json.loads(started.read_text())
        assert (
            "--network=none" in args
            and "--read-only" in args
            and "--cap-drop=ALL" in args
        )
        name = args[args.index("--name") + 1]
        clock = time.monotonic()
        task.cancel()
        try:
            await asyncio.wait_for(task, 2)
        except asyncio.CancelledError:
            pass
        else:
            raise AssertionError("Office cancellation lost")
        for _ in range(150):
            if removed.exists() and not Path(f"/proc/{pid}").exists():
                break
            await asyncio.sleep(0.02)
        proc = Path(f"/proc/{pid}/status")
        state = (
            [line for line in proc.read_text().splitlines() if line.startswith("State")]
            if proc.exists()
            else []
        )
        assert (
            removed.read_text() == name and not state and time.monotonic() - clock < 3
        ), (
            name,
            removed.read_text(),
            state,
            time.monotonic() - clock,
        )
    assert not list(root.glob("openwebui-official-office-*")) and not list(
        root.glob("eip-office-*")
    )
    print(
        "The native upload path prepared opaque MIME-only DOCX/ODT, RTF/DOC and pass-through PDF with the networkless Office image, reused the validated stock cache key across owners, preserved sources and cancelled/reaped a running conversion."
    )


async def main():
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        root = Path(tmp)
        inputs = Inputs(root)
        stack.enter_context(patch.dict(os.environ, {"TMPDIR": tmp}))
        stack.enter_context(patch.object(tempfile, "tempdir", tmp))
        stack.enter_context(
            patch.object(
                sources, "Files", SimpleNamespace(get_file_by_id_and_user_id=inputs.get)
            )
        )
        stack.enter_context(
            patch.object(
                sources, "Storage", SimpleNamespace(get_file=lambda path: path)
            )
        )
        pipe = Pipe(pending=PendingClarificationStore())
        await photos(root, inputs, pipe)
        await office(root, inputs, pipe)


if __name__ == "__main__":
    asyncio.run(main())
