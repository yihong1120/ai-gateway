"""Synthetic image, scoped Agent tool and paid vision provider for stock WebUI."""

import base64
import json
from hashlib import sha256
from io import BytesIO

from native_document_jobs import chat_turn, upload

SUMMARY = "Blue square on a yellow field"
QUESTION = "Which colours appear in the centre and in the background?"


def model_step(mode, payload, step):
    if step == 0:
        return "delegate_engineering", {"task": "回答本人上傳圖片中的顏色與形狀。"}
    if step in (1, 2):
        if step == 2:
            mode.vision_result = json.loads(payload["messages"][-1]["content"])
            assert mode.vision_result["summary"] == SUMMARY
        # Identical question and original digest should use the first paid vision receipt.
        return "understand_image", {
            "root": "uploads",
            "path": "input_1.png",
            "page": 1,
            "question": QUESTION,
        }
    if step == 3:
        assert json.loads(payload["messages"][-1]["content"]) == mode.vision_result
    assert step in (3, 4) and SUMMARY in json.dumps(payload["messages"])
    tool = "complete_assignment" if step == 3 else "complete_job"
    return tool, {"outcome": "completed", "summary": SUMMARY, "artifact_ids": []}


def model_reply(payload):
    from PIL import Image

    assert payload["user"] == "native-subject" and not payload.get("tools")
    parts = payload["messages"][1]["content"]
    assert parts[0] == {"type": "text", "text": QUESTION}
    media, data = parts[1]["image_url"]["url"].split(",", 1)
    assert media == "data:image/png;base64"
    with Image.open(BytesIO(base64.b64decode(data, validate=True))) as decoded:
        image = decoded.convert("RGB")
        assert image.size == (32, 32)
        expected = {(0, 88, 255): 16 * 16, (255, 230, 0): 32 * 32 - 16 * 16}
        assert {colour: count for count, colour in image.getcolors()} == expected
        assert image.getpixel((16, 16)) == (0, 88, 255)
    observation = {
        "summary": SUMMARY,
        "observations": ["Blue centre; yellow background."],
        "uncertainties": [],
    }
    return {
        "id": "scoped-vision-result",
        "model": payload["model"],
        "choices": [
            {
                "index": 0,
                "finish_reason": "stop",
                "message": {"role": "assistant", "content": json.dumps(observation)},
            }
        ],
        "usage": {"prompt_tokens": 9, "completion_tokens": 5, "total_tokens": 14},
    }


def check(db, client, owner, who, other):
    from PIL import Image

    image = Image.new("RGB", (32, 32), (255, 230, 0))
    image.paste((0, 88, 255), (8, 8, 24, 24))
    buf = BytesIO()
    image.save(buf, format="PNG")
    data = buf.getvalue()
    for account in [other, who]:
        item = upload(client, account, "layout.png", data, "image/png")
        turn = chat_turn(
            client,
            who,
            "company_work_assistant",
            "請讀取 layout.png，描述中央及周圍的顏色。",
            [item],
        )
        reply = client.post("/api/chat/completions", headers=who, json=turn)
        if account == other:
            assert reply.status_code in (403, 404, 422)
            assert not db.execute(
                "SELECT EXISTS(SELECT FROM company_agent.web_jobs WHERE owner=%s AND chat=%s)",
                (owner, turn["chat_id"]),
            ).fetchone()[0]
        else:
            assert reply.is_success and SUMMARY in reply.text, (
                reply.status_code,
                reply.text[:500],
            )
            ((receipt,),) = db.execute(
                "SELECT t.result FROM company_agent.web_jobs w JOIN company_agent.tool_receipts t ON w.engine_job=t.job AND w.owner=t.owner "
                "WHERE t.name='understand_image' AND w.status='done' AND w.owner=%s AND w.chat=%s",
                (owner, turn["chat_id"]),
            ).fetchall()
            result = json.loads(receipt)
            assert (
                result["summary"] == SUMMARY and result["page"] == result["pages"] == 1
            )
            assert result["sha256"] == sha256(data).hexdigest() and (
                result["root"],
                result["path"],
            ) == ("uploads", "input_1.png")
