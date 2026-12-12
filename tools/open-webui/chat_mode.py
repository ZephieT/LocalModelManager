"""
title: Local Model Manager chat mode
description: Keep remembered machine connections out of ordinary Open WebUI chats.
"""

import posixpath
from copy import deepcopy

from sqlalchemy import select

from open_webui.internal.db import get_async_db_context
from open_webui.models.chats import Chat
from open_webui.utils.machines import get_machine_json, machine_id_of


MANAGER_URLS = {"http://127.0.0.1:11500/v1", "http://localhost:11500/v1"}
FILTER_ID = "lmm_chat_mode"
MEMORY_TOOLS = {
    "search_memories", "list_memory_paths", "read_memory_path", "list_memories",
    "update_memory", "add_memory", "replace_memory_content", "delete_memory",
}


def public_controls(controls):
    # Only change the menu. The saved model still applies its inference defaults.
    controls = deepcopy(controls)
    for key in ("thinking", "reasoningEffort"):
        if key not in controls:
            continue
        control = controls[key]
        for option, item in control["options"].items():
            item["label"] = item["label"].removesuffix(f" \N{MIDDLE DOT} {option}")
        if control.get("display") != "slider":
            default = control["options"].get(control.pop("default", None))
            if default:
                control["description"] = f"默认选择{default['label']}。" + (control.get("description") or "")
    controls["lmm_mode"] = {
        "label": "会话模式",
        "description": "默认使用纯对话。工具模式需要连接机器并选择工作目录。",
        "options": {"chat": {"label": "纯对话"}, "tools": {"label": "工具模式"}},
    }
    return controls


async def require_directory(request, metadata, machine_id):
    if not machine_id:
        raise ValueError("工具模式需要先连接机器并选择工作目录。")

    # On the first turn WebUI already set and validated this path via /files/cwd.
    initial = metadata.get("initial_machine_cwd")
    if isinstance(initial, str) and initial.strip():
        return

    # Later turns omit machine_cwd. Read only the selection, not the message history.
    async with get_async_db_context() as db:
        directory = await db.scalar(
            select(Chat.chat["working_directory"].as_string()).where(
                Chat.id == metadata.get("chat_id"),
                Chat.user_id == metadata["user_id"],
                Chat.chat["machine_id"].as_string() == machine_id,
            )
        )
    if not isinstance(directory, str) or not directory.strip():
        raise ValueError("请在机器菜单中选择工作目录，再使用工具模式。")

    # A restarted terminal can report its home directory even for an existing chat.
    state = await get_machine_json(request, request.state.user, {**metadata, "machine_id": machine_id}, "/files/cwd")
    current = (state or {}).get("cwd")
    if not current or posixpath.normpath(current) != posixpath.normpath(directory):
        raise ValueError("终端当前目录与会话设置不一致，请重新选择工作目录。")


class Filter:
    def configure_models(self, models, base_urls):
        # urlIdx identifies the actual connection even if two providers share a model name.
        indices = {
            i for i, url in enumerate(base_urls)
            if isinstance(url, str) and url.strip().rstrip("/") in MANAGER_URLS
        }
        sources = {model["id"]: model for model in models if not model.get("preset")}
        for model in models:
            info = model.get("info") or {}
            source = sources.get(info.get("base_model_id"), {}) if model.get("preset") else model
            if source.get("owned_by") != "openai" or source.get("urlIdx") not in indices:
                continue
            meta = info.get("meta") or {}
            params = info.get("params") or {}
            filters = list(meta.get("filterIds") or [])
            if FILTER_ID not in filters:
                filters.append(FILTER_ID)
            model["info"] = {
                **info,
                "meta": {**meta, "filterIds": filters},
                "params": {**params, "model_controls": public_controls(params.get("model_controls") or {})},
            }

    async def inlet(self, body: dict, __metadata__: dict, __request__) -> dict:
        if not __metadata__.get("session_id"):
            return body
        controls = (__metadata__.get("params") or {}).get("model_controls") or {}
        choice = controls.get(body.get("model")) or {}
        if choice.get("lmm_mode") == "tools":
            await require_directory(__request__, __metadata__, machine_id_of(body))
            return body

        # This callback runs before machine discovery and system prompt injection.
        for key in ("machine_id", "terminal_id", "machine_cwd", "terminal_cwd", "initial_machine_cwd"):
            body.pop(key, None)
            __metadata__.pop(key, None)

        features = body.get("features") or {}
        selected = body.get("tools") is not None or body.get("tool_ids") or body.get("skill_ids") or any(
            features.get(k) for k in ("web_search", "image_generation", "video_generation", "code_interpreter")
        )
        __metadata__["lmm_plain_chat"] = not selected
        return body

    def request(self, body: dict, __metadata__: dict) -> dict:
        if not __metadata__.get("lmm_plain_chat"):
            return body

        # Keep only native memory tools WebUI already enabled for this user and model.
        # Filter both the provider schemas and the server's callable registry.
        memory = {
            name: tool for name, tool in (__metadata__.get("tools") or {}).items()
            if name in MEMORY_TOOLS and tool.get("type") == "builtin"
        }
        if memory:
            __metadata__["tools"] = memory
            body["tools"] = [{"type": "function", "function": tool["spec"]} for tool in memory.values()]
        else:
            for key in ("tools", "tool_choice", "parallel_tool_calls"):
                body.pop(key, None)
            __metadata__.pop("tools", None)
        return body
