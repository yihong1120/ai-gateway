"""Publish already committed messages through Open WebUI's Socket.IO API."""


async def publish(owner, request):
    from open_webui.models.chats import Chats
    from open_webui.socket.main import get_event_emitter

    room, message_id = request["chat"], request["message"]
    chat = await Chats.get_chat_by_id_and_user_id(room, owner)
    if chat is None:
        return
    message = chat.chat.get("history", {}).get("messages", {}).get(message_id, {})
    if (
        message.get("role") != "assistant"
        or message.get("company_agent_job_id") != request["job"]
        or message.get("company_agent_chat_revision") != request["revision"]
    ):
        return
    emitter = await get_event_emitter(
        {"user_id": owner, "chat_id": room, "message_id": message_id}, update_db=False
    )
    if emitter is not None:
        await emitter({"type": "status", "data": message["statusHistory"][-1]})
        await emitter(
            {
                "type": "chat:completion",
                "data": {k: message[k] for k in ("content", "output", "done")},
            }
        )
