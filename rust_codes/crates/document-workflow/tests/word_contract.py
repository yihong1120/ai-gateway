"""Compare the native editable export against Python's positioned DOCX contract."""

from pathlib import Path
import base64
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import subprocess
from tempfile import TemporaryDirectory
import threading
from zipfile import ZipFile

import docx
from PIL import Image
import pymupdf

workspace = Path(__file__).resolve().parents[3]
exe = workspace / "target/debug/render-document-word"
read = workspace / "target/debug/read-document-source"


class Spotting(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert body["promptLabel"] == "spotting" and body["useLayoutDetection"] is False
        assert base64.b64decode(body["file"]).startswith(b"%PDF-")
        items = [
            {
                "prunedResult": {
                    "width": 200,
                    "height": 150,
                    "page_index": i,
                    "spotting_res": dict(rec_texts=txt, rec_polys=polys),
                }
            }
            for i, (txt, polys) in enumerate(
                [
                    (
                        ["Editable & <input>", "DO NOT REPLACE SEAL"],
                        [
                            [[10, 15], [170, 15], [170, 34], [10, 34]],
                            [[10, 60], [170, 60], [170, 79], [10, 79]],
                        ],
                    ),
                    ([], []),
                ]
            )
        ]
        response = json.dumps(
            {"errorCode": 0, "result": {"layoutParsingResults": items}}
        ).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(response)))
        self.end_headers()
        self.wfile.write(response)


with TemporaryDirectory() as tmp:
    base = Path(tmp)
    pdf = base / "input.pdf"
    original = pymupdf.open()
    p = original.new_page(width=200, height=150)
    p.insert_text((10, 30), "Ordinary black text", fontsize=14)
    p.draw_rect(
        pymupdf.Rect(10, 60, 170, 79), color=(0.7, 0.05, 0.05), fill=(0.7, 0.05, 0.05)
    )
    original.new_page(width=200, height=150)
    original.save(pdf)
    original.close()
    srv = ThreadingHTTPServer(("127.0.0.1", 0), Spotting)
    thread = threading.Thread(target=srv.serve_forever, daemon=True)
    thread.start()
    try:
        out = base / "rendered.docx"
        subprocess.run(
            [
                exe,
                pdf,
                out,
                "--spotting",
                "--paddle-url",
                f"http://127.0.0.1:{srv.server_port}",
            ],
            check=True,
        )
    finally:
        srv.shutdown()
        srv.server_close()
    w = docx.Document(out)
    assert len(w.sections) == 2 and [p.text for p in w.paragraphs if p.text] == [
        "Editable & <input>"
    ]
    assert w.styles["Normal"].font.name == "DFKai-SB"
    with ZipFile(out) as f:
        png = Image.open(io.BytesIO(f.read("word/media/page1.png")))
        assert png.getpixel((200, 290))[0] > png.getpixel((200, 290))[1] + 80
        assert (
            min(channel[0] for channel in png.crop((50, 65, 560, 141)).getextrema())
            == 255
        )
    # Round trip through the installation's actual networkless Word converter.
    run = subprocess.run(
        [read, out, "--paddle-url", "http://127.0.0.1:1"],
        capture_output=True,
        text=True,
    )
    # The imported DOCX has a raster on every page, so read-document-source
    # selects OCR. Conversion must finish and reach that OCR contract.
    assert run.returncode == 1 and "GPU OCR" in run.stderr, run.stderr
    rotated = base / "rotated.pdf"
    with pymupdf.open() as sample:
        p = sample.new_page(width=812, height=350)
        p.insert_text((20, 65), "Read Me")
        p.set_rotation(90)
        sample.save(rotated)
    ro = base / "rotated.docx"
    subprocess.run([exe, rotated, ro], check=True)
    from lxml import etree

    with ZipFile(ro) as archive:
        tree = etree.fromstring(archive.read("word/document.xml"))
        ns = {"w": "http://schemas.openxmlformats.org/wordprocessingml/2006/main"}
        frames = tree.xpath("//w:framePr/@w:x", namespaces=ns)
        assert len(frames) == 1 and 280 * 20 <= int(frames[0]) <= 285 * 20
    print(
        "Editable report passed actual python-docx, seal/background, XML text escaping, blank page, loopback spotting and isolated LibreOffice import."
    )
