"""Run after cargo build -p modeld. Add --lan to exercise private IPv4 listeners."""

import argparse
from contextlib import nullcontext
from http.server import BaseHTTPRequestHandler, HTTPServer
import ipaddress
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import struct
import subprocess
import tempfile
import time
from urllib import error, request

HERE = Path(__file__).resolve().parent
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", HERE.parents[1] / "target"))
MODELD = TARGET / "debug" / ("modeld.exe" if os.name == "nt" else "modeld")
A = "tiny-test-q4_k_m"
B = "second-test-q4_k_m"
MUSE = "muse-glimmer-1.5-30b"
CHAT = "/v1/chat/completions"
HTTP = request.build_opener(request.ProxyHandler({}))


def call(base, path, data=None, *, key=None, method=None, expected=200, stream=False):
    headers = {"Content-Type": "application/json"}
    if key:
        headers["Authorization"] = f"Bearer {key}"
    body = None if data is None else json.dumps(data).encode()
    req = request.Request(base + path, data=body, headers=headers, method=method)
    try:
        # An engine that ignores its stop request is ended after 15 seconds.
        response = HTTP.open(req, timeout=20)
    except error.HTTPError as exc:
        response = exc
    if stream:
        return response
    with response:
        assert response.status == expected, (path, response.status)
        return json.load(response) if "json" in response.headers.get_content_type() else None


def chat(model):
    return {"model": model, "messages": [{"role": "user", "content": "hi"}]}


def template_model(path, template):
    # A GGUF header with a deliberately larger training limit than our profiles.
    def string(value):
        data = value.encode()
        return struct.pack("<Q", len(data)) + data

    data = bytearray(path.read_bytes())
    count, = struct.unpack_from("<Q", data, 16)
    struct.pack_into("<Q", data, 16, count + 1)
    context = string("llama.context_length") + struct.pack("<I", 4)
    struct.pack_into("<I", data, data.index(context) + len(context), 262144)
    data[24:24] = string("tokenizer.chat_template") + struct.pack("<I", 8) + string(template)
    path.write_bytes(data)


def check_discovery(base, client, key):
    for model, context, args in ((A, 81920, ["--reasoning-effort", "high"]), (B, 51200, ["--reasoning", "off"])):
        load = {"ctx_size": context, "extra_args": args}
        if model == B:
            load["mmproj"] = str(HERE / "tiny-test-Q4_K_M.gguf")
        call(base, f"/lmm/models/{model}/profile", {"load": load}, method="PUT")
    call(client, "/v1/model/info", expected=401)
    call(client, "/lmm/clients/opencode/export-plugin", {}, key=key, expected=404)
    info = call(client, "/v1/model/info", key=key)
    entries = {row["model_name"]: row["model_info"] for row in info["data"]}
    assert set(entries) == {A, B}
    assert entries[A]["supported_reasoning_efforts"] == ["off", "low", "high", "xhigh"]
    assert entries[B]["supported_reasoning_efforts"] == ["off", "on"]
    # Clients get the real capacity and decide themselves when to compact.
    assert entries[A]["max_input_tokens"] == 81920 and entries[B]["max_input_tokens"] == 51200
    assert all(set(m["lmm"]) == {"name", "reasoning"} and "max_output_tokens" not in m for m in entries.values())
    call(base, "/lmm/clients/compaction", expected=400)
    assert all(m["supports_function_calling"] for m in entries.values())
    variants = client + "/variants"
    call(client, f"/v1/models/{A}", expected=401)
    call(variants, "/v1/models", expected=401)
    call(variants, CHAT, chat(A + ":high"), expected=401)
    call(variants, "/v1/models/private-test-q4_k_m:off", key=key, expected=404)
    call(variants, f"/v1/models/{B}:high", key=key, expected=404)
    call(client, f"/v1/models/{A}:high", key=key, expected=404)
    for row in call(client, "/v1/models", key=key)["data"]:
        assert call(client, "/v1/models/" + row["id"], key=key) == row
        assert row["context_length"] == row["max_input_tokens"]
    expanded = {row["id"]: row for row in call(variants, "/v1/models", key=key)["data"]}
    expected_ids = {A, B} | {f"{model}:{level}" for model, info in entries.items() for level in info["supported_reasoning_efforts"]}
    assert set(expanded) == expected_ids
    for name, row in expanded.items():
        model, separator, level = name.partition(":")
        info = entries[model]
        assert call(variants, "/v1/models/" + name.replace(":", "%3A"), key=key) == row
        assert row["context_length"] == row["max_input_tokens"] == info["max_input_tokens"]
        assert row["name"] == info["lmm"]["name"] + separator + level
    native = client + "/opencode"
    call(native, "/v1/model/info", expected=401)
    call(native, CHAT, chat(A), expected=401)
    call(native, "/chat/completions", chat(A), expected=401)
    call(native, "/lmm/status", key=key, expected=404)
    call(base, "/opencode/v1/model/info", expected=404)
    choices = {A, B, A + ":off", A + ":low", A + ":high", A + ":xhigh", B + ":off", B + ":on"}
    catalog = {row["model_name"]: row["model_info"] for row in call(native, "/v1/model/info", key=key)["data"]}
    assert set(catalog) == {row["id"] for row in call(native, "/v1/models", key=key)["data"]} == choices
    for name, row in catalog.items():
        model = name.split(":")[0]
        assert row["max_input_tokens"] == entries[model]["max_input_tokens"]
        assert row["supports_function_calling"] and not row["supports_reasoning"]
        assert row["supports_vision"] == (model == B)
    # A saved output limit reaches every choice of the model, and only that model.
    endpoint = f"/lmm/models/{B}/profile"
    profile = call(base, endpoint)
    call(base, endpoint, {**profile, "sampling": {"max_tokens": 8192}}, method="PUT")
    updated = call(native, "/v1/model/info", key=key)["data"]
    assert {(r["model_name"].split(":")[0], r["model_info"].get("max_output_tokens")) for r in updated} == {(A, None), (B, 8192)}
    call(base, endpoint, profile, method="PUT")
    call(client, CHAT, chat(A + ":high"), key=key, expected=404)
    call(native, CHAT, chat("private-test-q4_k_m:off"), key=key, expected=404)
    for name in [A + ":medium", A + ":", B + ":high", B + ":on:off"]:
        call(native, CHAT, chat(name), key=key, expected=400)
    for fields in [{"reasoning_effort": "low"}, {"chat_template_kwargs": {"enable_thinking": False}}, {"extra_args": []}]:
        call(native, CHAT, {**chat(A + ":high"), **fields}, key=key, expected=400)
    tags = {m["name"]: m for m in call(client, "/api/tags", key=key)["models"]}
    assert set(tags) == {A, B} and tags[A]["digest"] != tags[B]["digest"]
    thinking = {
        A: {"values": [False, "low", "high", "xhigh"], "default": "high"},
        B: {"values": [False, True], "default": False},
    }
    for model, context in ((A, 81920), (B, 51200)):
        show = call(client, "/api/show", {"model": model}, key=key)
        assert show["details"] == tags[model]["details"]
        assert "thinking" in show["capabilities"]
        assert ("vision" in show["capabilities"]) == entries[model]["supports_vision"] == (model == B)
        assert show["thinking"] == thinking[model]
        assert show["model_info"]["general.context_length"] == entries[model]["max_input_tokens"] == context
    for fields in [
        {"chat_template_kwargs": {"enable_thinking": "false"}},
        {"chat_template_kwargs": {"enable_thinking": True, "template": "ignored?"}},
        {"reasoning_effort": "high", "chat_template_kwargs": {"enable_thinking": False}},
        {"reasoning_effort": "medium"},
    ]:
        call(client, CHAT, {**chat(A), **fields}, key=key, expected=400)
    assert not call(base, "/api/ps")["models"], "discovery and rejected requests must not start an engine"


def check_folders(base, root):
    endpoint = "/lmm/model-dirs"
    original = (root / "config.toml").read_bytes()
    configured = str(root / "models")
    call(base, endpoint, {"action": "pause", "path": configured})
    assert A not in {m["id"] for m in call(base, "/lmm/models")["models"]}
    folder = root / "extra 模型"
    folder.mkdir()
    model = folder / "added.gguf"
    shutil.copy(HERE / "tiny-test-Q4_K_M.gguf", model)
    add = {"action": "add", "path": str(folder)}
    call(base, endpoint, add)
    assert "added" in call(base, "/lmm/sharing")["available"]
    duplicate = call(base, endpoint, add, expected=409)
    assert duplicate["error"]["code"] == "duplicate"
    call(base, endpoint, {"action": "remove", "path": str(folder)})
    assert model.is_file()
    call(base, endpoint, {"action": "resume", "path": configured})
    assert original == (root / "config.toml").read_bytes()


def check_sync(base, root):
    endpoint = "/lmm/clients/opencode"
    enabled = call(base, endpoint, {"auto_sync": True}, method="PUT")
    destination = root / "opencode/opencode.json"
    assert enabled["auto_sync"] and Path(enabled["path"]).samefile(destination)
    original = json.loads(destination.read_text())
    # A temporary gap between local loads must not clear the last good list.
    call(base, "/lmm/settings", {"auto_load": False}, method="PUT")
    assert call(base, endpoint)["state"] == "empty"
    assert json.loads(destination.read_text()) == original
    call(base, "/lmm/settings", {"auto_load": True}, method="PUT")
    original["providers"]["lmm"]["name"] = "Manual edit"
    destination.write_text(json.dumps(original))
    assert call(base, endpoint)["state"] == "modified"
    unrelated = root / "sharing.json"
    healthy = unrelated.read_bytes() if unrelated.exists() else None
    unrelated.write_text("{")
    assert not call(base, endpoint, {"auto_sync": False}, method="PUT")["auto_sync"]
    assert unrelated.read_text() == "{" and not (root / "opencode-sync.json").exists()
    assert json.loads(destination.read_text()) == original
    unrelated.unlink()
    if healthy is not None:
        unrelated.write_bytes(healthy)


def check_grants(base, client, key):
    path = "/lmm/sharing/devices"
    device = call(base, path, {"name": "desktop", "models": [A]})
    limited = device["key"]
    endpoint = path + "/" + device["id"]
    state = call(base, "/lmm/sharing")
    assert limited not in json.dumps(state) and "digest" not in json.dumps(state)
    assert [m["id"] for m in call(client, "/v1/models", key=limited)["data"]] == [A]
    assert call(base, "/lmm/sharing/recent")[0]["device"] == "desktop"
    call(client, f"/v1/models/{B}", key=limited, expected=404)
    call(client + "/opencode", CHAT, chat(B + ":on"), key=limited, expected=404)
    call(client, "/api/show", {"model": B}, key=limited, expected=404)
    call(client, "/api/chat", chat(B), key=limited, expected=404)
    call(client, "/v1/messages", chat(B), key=limited, expected=404)
    call(client, "/v1/messages/count_tokens", chat(B), key=limited, expected=404)
    assert not call(base, "/api/ps")["models"]
    call(base, endpoint, {"name": "desktop", "models": [B]}, method="PUT")
    assert [m["id"] for m in call(client, "/v1/models", key=limited)["data"]] == [B]
    assert call(client, CHAT, chat(B), key=limited)["choices"]
    row = call(base, "/lmm/requests")["requests"][0]
    assert (row["origin"], row["device_id"], row["device"], row["model_id"]) == ("lan", device["id"], "desktop", B)
    call(base, f"/lmm/models/{B}/unload", {})
    assert len(call(client, "/v1/models", key=key)["data"]) == 2
    for ids in [[A], [A, B]]:
        call(base, "/lmm/sharing", {"enabled": True, "models": ids}, method="PUT")
    assert not call(client, "/v1/models", key=limited)["data"]
    call(base, endpoint, {}, method="DELETE")
    call(client, "/v1/models", key=limited, expected=401)


def check_pair(base, client, root, env):
    """A second Manager must keep two credentials at one address separate."""
    receiver = root / "receiver"
    receiver.mkdir()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    other = f"http://127.0.0.1:{port}"
    (receiver / "config.toml").write_text(f"gateway_port = {port}\nprobe_ports = []\n")
    child_env = dict(env, LMM_CONFIG_DIR=str(receiver), HOME=str(receiver), XDG_CONFIG_HOME=str(receiver))
    devices = {A: call(base, "/lmm/sharing/devices", {"name": A, "models": [A]})}
    child = subprocess.Popen([MODELD], env=child_env)

    def wait_for(expected):
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            rows = call(other, "/lmm/remotes")["servers"]
            actual = {r["name"]: (r["service_status"], r["models"]) for r in rows}
            if actual == expected:
                return
            time.sleep(0.25)
        raise AssertionError(actual)

    try:
        for _ in range(100):
            try:
                call(other, "/lmm/status")
                break
            except error.URLError:
                time.sleep(0.1)
        # One connection with a key typed by hand, one with a pairing code.
        call(other, "/lmm/remotes", {"name": A, "api_key": devices[A]["key"], "base_url": client + "/v1"})
        address = client.removeprefix("http://")

        def pair(code, expected=200, at=address):
            reply = call(other, "/lmm/remotes/pair", {"name": B, "address": at, "code": code}, expected=expected)
            assert code not in json.dumps(reply) and "key" not in reply
            return reply if expected == 200 else reply["error"]["code"]

        assert pair("12345678", 502) == "rejected"
        grant = {"name": B, "models": [B]}
        code = call(base, "/lmm/sharing/pairing", grant)["code"]
        assert code not in json.dumps([call(base, "/lmm/sharing/pairing"), call(base, "/lmm/sharing")])
        assert pair("1234", 400) == "invalid_code"
        assert pair(code, 400, "http://") == "invalid_address"
        assert pair(code, 400, other) == "own_address"
        wrong = f"{(int(code) + 1) % 10**8:08}"
        assert pair(wrong, 502) == "rejected"
        assert call(base, "/lmm/sharing/pairing")["pairing"]["tries_left"] == 4
        assert pair(f"{code[:4]} {code[4:]}")["models"] == [B]
        assert call(base, "/lmm/sharing/pairing")["pairing"]["state"] == "done"
        assert pair(code, 502) == "rejected"
        secrets_seen = (root / "sharing.json").read_text() + json.dumps(call(base, "/lmm/sharing/recent"))
        assert code not in secrets_seen and '"Pairing"' in secrets_seen
        online = {model: ("online", [model]) for model in (A, B)}
        wait_for(online)
        assert call(other, CHAT, chat(A))["choices"]
        call(base, "/lmm/sharing", {"enabled": False}, method="PUT")
        wait_for({model: ("unreachable", []) for model in (A, B)})
        call(base, "/lmm/sharing", {"enabled": True}, method="PUT")
        wait_for(online)
        call(base, "/lmm/sharing/devices/" + devices[A]["id"], {}, method="DELETE")
        wait_for({A: ("auth_required", []), B: online[B]})
        assert call(other, CHAT, chat(B))["choices"]
    finally:
        child.terminate()
        child.wait(timeout=15)


def exercise(base, lan, pair=None):
    with HTTP.open(base + "/", timeout=5) as page:
        assert page.headers.get("X-Frame-Options") == "DENY"
        assert page.headers.get("Cache-Control") == "no-store"
    assert not call(base, "/lmm/sharing")["enabled"]
    assert call(base, "/lmm/status")["legacy_bind"]
    client = base
    key = None
    if lan:
        state = call(base, "/lmm/sharing", {"enabled": True, "models": [A, B]}, method="PUT")
        assert state["addresses"], state["errors"]
        client = state["addresses"][0]
        key = call(base, "/lmm/sharing/key/reveal", {})["key"]
        check_discovery(base, client, key)
        check_grants(base, client, key)
        if pair:
            check_pair(base, client, *pair)
        call(client, "/v1/models", expected=401)
        assert call(base, "/lmm/sharing/recent")[0]["status"] == 401
        call(client, "/lmm/sharing/recent", key=key, expected=404)
        call(client, "/lmm/status", key=key, expected=404)
        call(client, "/lmm/model-dirs", key=key, expected=404)
        call(client, "/lmm/engines/llamacpp/path", {"path": ""}, method="PUT", key=key, expected=404)
        call(client, "/lmm/engines/test", {}, key=key, expected=404)
        assert {m["id"] for m in call(client, "/v1/models", key=key)["data"]} == {A, B}
        call(client, CHAT, chat("private-test-q4_k_m"), key=key, expected=404)
        call(client, CHAT, {**chat(A), "extra_args": []}, key=key, expected=400)

    check_engine_levels(base)

    with call(client, CHAT, {**chat(A), "stream": True, "max_tokens": 70}, key=key, stream=True) as response:
        assert response.status == 200
        parts = 0
        for line in response:
            if b"[DONE]" in line:
                break
            if b'"content"' in line:
                parts += 1
                if parts == 3:
                    started = time.monotonic()
                    with call(client, CHAT, chat(B), key=key, stream=True) as busy:
                        assert busy.status == 409 and int(busy.headers["Retry-After"]) > 0
                        assert json.load(busy)["error"]["type"] == "model_busy"
                    assert 0.9 < time.monotonic() - started < 5, "waits switch_wait_secs for the answer to end"
                    if lan:
                        recent = call(base, "/lmm/sharing/recent")
                        assert recent[0]["status"] == 409 and recent[1]["result"] == "running"
                    call(base, f"/lmm/models/{A}/unload", {}, expected=409)
        else:
            raise AssertionError("stream ended without [DONE]")
        assert parts == 70

    # The stream may still be closing. The refused request is in the log too.
    for _ in range(50):
        rows = call(base, "/lmm/requests")["requests"]
        if rows[0]["completion_tokens"] == 70:
            break
        time.sleep(0.1)
    origin = "lan" if lan else "local"
    assert [(r["model_id"], r["status"], r["result"], r["origin"], r["device"]) for r in rows[:2]] == [
        (A, 200, "done", origin, None), (B, 409, "failed", origin, None)], rows[:2]
    assert rows[0]["gen_tps"] > 0 and "private-test" not in json.dumps(rows)

    check_client_errors(base, client, key, lan)

    configured = next(f for f in call(base, "/lmm/model-dirs")["folders"] if f["source"] == "folder")
    active = call(base, "/lmm/model-dirs", {"action": "pause", "path": configured["path"]}, expected=409)
    assert active["error"]["code"] == "in_use"
    call(base, f"/lmm/models/{B}/load", {"params": {"ctx_size": -1}}, expected=409)
    budget = call(base, f"/lmm/models/{B}/load", {"params": {"ctx_size": 1_000_000_000}}, expected=409)
    assert budget["error"]["type"] == "not_enough_memory"
    assert call(base, "/api/ps")["models"][0]["model"] == A
    check_residency(base, client, key, lan)
    assert call(client, CHAT, chat(B), key=key)["choices"]
    if lan:
        assert call(client + "/variants", CHAT, chat(B + ":on"), key=key)["choices"]
        recent = call(base, "/lmm/sharing/recent")
        assert recent[0]["model"] == B and recent[0]["effort"] == "on" and recent[0]["result"] == "done"
        assert recent[0]["api"] == "Variants" and key not in json.dumps(recent)
        call(base, f"/lmm/models/{A}/test", {"prompt": "test", "effort": "invalid"}, expected=400)
        assert call(base, "/api/ps")["models"][0]["model"] == B
        with call(client, CHAT, {**chat(B), "stream": True, "max_tokens": 128}, key=key, stream=True) as response:
            assert b"content" in response.readline()
        for _ in range(50):
            if call(base, "/lmm/sharing/recent")[0]["result"] == "stopped":
                break
            time.sleep(0.1)
        else:
            raise AssertionError("client disconnect did not stop the request")
        with call(base, f"/lmm/models/{B}/test", {"prompt": "test", "effort": "off"}, stream=True) as response:
            assert response.status == 200 and b"[DONE]" in response.read()
            record = call(base, f"/lmm/models/{B}/monitor")["last"]
            assert record["test_id"] == response.headers["x-lmm-test-id"] and record["gen_tps"] > 0
            assert int(response.headers["x-lmm-load-ms"]) >= 0
        call(client, CHAT, chat("fake-upstream"), key=key, expected=404)
        check_anthropic_reasoning(base, client, key)
        assert call(client, "/v1/messages", chat(B), key=key)["content"]
        # The engine counts for the running model; for the other one the gateway estimates
        # rather than switching to it.
        count = "/v1/messages/count_tokens"
        assert call(client, count, chat(B), key=key) == {"input_tokens": 12}
        assert call(client, count, chat(A), key=key)["input_tokens"] > 0
        assert [m["model"] for m in call(client, "/api/ps", key=key)["models"]] == [B]
        # Codex and Open WebUI name the effort inside "reasoning".
        ask = {"model": B, "input": "hi", "max_output_tokens": 2}
        assert call(client, "/v1/responses", {**ask, "reasoning": {"effort": "medium"}}, key=key)["output"]
        call(client, "/v1/responses", {**ask, "reasoning": {"effort": "turbo"}}, key=key, expected=400)
        assert call(client, "/api/chat", {**chat(B), "stream": False}, key=key)["done"]
        call(base, "/lmm/sharing", {"enabled": True, "models": [A]}, method="PUT")
        assert [r["model_name"] for r in call(client, "/v1/model/info", key=key)["data"]] == [A]
        call(client + "/opencode", CHAT, chat(B + ":on"), key=key, expected=404)
        call(client + "/variants", f"/v1/models/{B}:on", key=key, expected=404)
        call(client + "/variants", CHAT, chat(B + ":on"), key=key, expected=404)
        call(client, "/api/show", {"model": B}, key=key, expected=404)
        assert not call(client, "/api/ps", key=key)["models"]
        call(client, CHAT, chat(B), key=key, expected=404)
        call(base, "/lmm/sharing/key/rotate", {})
        call(client, "/v1/models", key=key, expected=401)
        call(client + "/opencode", CHAT, chat(A + ":high"), key=key, expected=401)
        call(base, "/lmm/sharing", {"enabled": False}, method="PUT")


def check_anthropic_reasoning(base, client, key):
    """Anthropic clients choose reasoning with thinking.type and output_config.effort."""

    def seen(model, fields, expected=200):
        answer = call(client, "/v1/messages", {**chat(model), "max_tokens": 16, **fields}, key=key, expected=expected)
        return answer["seen"] if expected == 200 else answer

    on_off = {"enable_thinking": False}
    # B's template only has an on/off switch: any named effort means thinking on.
    assert seen(B, {"thinking": {"type": "disabled"}})["chat_template_kwargs"] == on_off
    both = seen(B, {"thinking": {"type": "adaptive"}, "output_config": {"effort": "high"}})
    # llama.cpp reads only chat_template_kwargs here, so the effort is not sent twice.
    assert both["chat_template_kwargs"] == {"enable_thinking": True} and "output_config" not in both
    # The catalog lists off and on for such a model, so both are accepted here too.
    assert seen(B, {"output_config": {"effort": "on"}})["chat_template_kwargs"] == {"enable_thinking": True}
    assert seen(B, {"output_config": {"effort": "low", "format": {"type": "json_schema", "schema": {}}}})["output_config"] == {
        "format": {"type": "json_schema", "schema": {}}
    }
    recent = call(base, "/lmm/sharing/recent")[0]
    assert recent["api"] == "Anthropic" and recent["effort"] == "low" and recent["model"] == B
    # Images reach the engine as Anthropic content blocks.
    image = {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}
    photo = {"messages": [{"role": "user", "content": [image, {"type": "text", "text": "what is this?"}]}]}
    assert seen(B, photo)["images"] == 1
    # A's template checks the level against an allowlist.
    assert seen(A, {"thinking": {"type": "enabled", "budget_tokens": 2048}, "output_config": {"effort": "xhigh"}}) == {
        "chat_template_kwargs": {"enable_thinking": True, "reasoning_effort": "xhigh"},
        "thinking": {"type": "enabled", "budget_tokens": 2048},
        "images": 0,
    }
    off = seen(A, {"output_config": {"effort": "off"}})["chat_template_kwargs"]
    assert off == {"enable_thinking": False, "reasoning_effort": "off"}
    assert "reasoning_effort" not in seen(A, {"reasoning_effort": "low"})
    for model, fields in [
        (A, {"output_config": {"effort": "max"}}),
        (A, {"thinking": {"type": "disabled"}, "output_config": {"effort": "high"}}),
        (A, {"thinking": {"type": "enabled"}, "output_config": {"effort": "off"}}),
        (A, {"thinking": {"type": "sometimes"}}),
        (A, {"output_config": {"effort": "on"}}),
        (B, {"output_config": {"effort": "turbo"}}),
    ]:
        assert seen(model, fields, 400)["error"]["message"] == "unsupported reasoning option for this model"
    for fields in [{"output_config": {"effort": "high", "task_budget": 1}}, {"output_config": "high"}, {"chat_template_kwargs": on_off}]:
        seen(B, fields, 400)


def check_residency(base, client, key, lan):
    """keep_alive, ttl, pins and Ollama's requests without a prompt."""

    def row(model):
        return next(m for m in call(base, "/lmm/models")["models"] if m["id"] == model)

    def wait_unloaded(model):
        for _ in range(100):
            if row(model)["instance"] is None:
                return
            time.sleep(0.1)
        raise AssertionError(f"{model} stayed loaded")

    def unload_reason(model):
        events = call(base, "/lmm/events/recent")["events"]
        return next(e["reason"] for e in reversed(events) if e["code"] == "model_unloaded" and e["model_id"] == model)

    def clear():
        for model in (A, B):
            if row(model)["instance"]:
                call(base, f"/lmm/models/{model}/unload", {})

    generate = "/api/generate"
    unload = {"model": A, "keep_alive": 0}

    # A request without a prompt loads the model; the next one with keep_alive 0 unloads it.
    clear()
    assert call(client, generate, {"model": A, "keep_alive": "10m"}, key=key)["done_reason"] == "load"
    stay = row(A)["residency"]
    assert stay["loaded_by"] == ("remote" if lan else "client")
    assert stay["idle_limit"] == {"secs": 600, "source": "request"} and stay["unload_at"] > time.time() + 500
    assert "expires_at" in call(base, "/api/ps")["models"][0]
    assert call(client, generate, unload, key=key)["done_reason"] == "unload"
    assert row(A)["instance"] is None and unload_reason(A) == "client_request"
    assert call(client, generate, unload, key=key)["done_reason"] == "unload"

    # keep_alive 0 on a real request unloads after the answer, and ttl works on /v1.
    assert call(client, "/api/chat", {**chat(A), "stream": False, "keep_alive": 0}, key=key)["done"]
    wait_unloaded(A)
    assert unload_reason(A) == "keep_alive"
    assert call(client, CHAT, {**chat(A), "ttl": 1}, key=key)["choices"]
    wait_unloaded(A)

    # A model loaded by hand ignores all of that.
    call(base, f"/lmm/models/{A}/load", {})
    assert call(client, "/api/chat", {**chat(A), "stream": False, "keep_alive": 0}, key=key)["done"]
    time.sleep(1.5)
    assert row(A)["instance"] and row(A)["residency"] == {"loaded_by": "user", "idle_limit": None, "unload_at": None}
    if lan:
        # Only its own load, and only within the limits of this computer.
        assert isinstance(call(client, generate, unload, key=key, expected=403)["error"], str)
        clear()
        call(base, "/lmm/settings", {"residency": {"idle_unload_minutes": 5}}, method="PUT")
        assert call(client, "/api/chat", {**chat(A), "stream": False, "keep_alive": -1}, key=key)["done"]
        assert row(A)["residency"]["idle_limit"] == {"secs": 300, "source": "default"}
        # Once this computer uses the model too, the device has no say any more.
        assert call(base, "/api/chat", {**chat(A), "stream": False})["done"]
        call(client, generate, unload, key=key, expected=403)
        call(base, "/lmm/settings", {"residency": {"idle_unload_minutes": 0}}, method="PUT")
        call(client, f"/lmm/models/{A}/pin", {"pinned": True}, method="PUT", key=key, expected=404)

    # A pinned model stays, whoever asks for another one.
    assert call(base, f"/lmm/models/{A}/pin", {"pinned": True}, method="PUT")["pinned"] and row(A)["pinned"]
    with call(client, CHAT, chat(B), key=key, stream=True) as refused:
        error = json.load(refused)["error"]
        assert refused.status == 409 and error["type"] == "model_pinned" and refused.headers["x-should-retry"] == "false"
        assert (A in json.dumps(error)) != lan
    with call(client, "/api/chat", chat(B), key=key, stream=True) as refused:
        assert refused.status == 409 and refused.headers["x-should-retry"] == "false" and isinstance(json.load(refused)["error"], str)
    assert "pinned" in call(base, generate, unload, expected=403)["error"]
    assert call(base, f"/lmm/models/{B}/load", {}, expected=409)["error"]["details"]["models"] == [A]
    assert call(base, f"/lmm/models/{B}/load", {"replace_pinned": True})["unloaded"] == [A]
    call(base, f"/lmm/models/{A}/pin", {"pinned": False}, method="PUT")
    call(base, "/lmm/settings", {"residency": {"switch_wait_secs": 301}}, method="PUT", expected=400)

    # Ollama's embedding endpoints.
    many = call(client, "/api/embed", {"model": B, "input": ["one", "three"], "truncate": True}, key=key)
    assert many["embeddings"] == [[3, 0, 0.5], [5, 1, 0.5]] and many["prompt_eval_count"] == 4
    assert call(client, "/api/embed", {"model": B, "input": "one"}, key=key)["embeddings"] == [[3, 0, 0.5]]
    assert call(client, "/api/embeddings", {"model": B, "prompt": "one"}, key=key) == {"embedding": [3, 0, 0.5]}
    assert call(client, "/api/embed", {"model": B}, key=key)["embeddings"] == []
    call(client, "/api/embed", {"model": B, "input": [1]}, key=key, expected=400)
    error = call(client, "/api/embed", {"model": B, "input": "overflow"}, key=key, expected=400)["error"]
    assert isinstance(error, str) and ("too large" in error) != lan
    call(client, "/api/embed", {"model": "missing-model", "input": "x"}, key=key, expected=404)
    call(base, f"/lmm/models/{A}/load", {})


def check_client_errors(base, client, key, lan):
    # Conversations with photos exceed axum's 2 MiB default body limit.
    big = {**chat(A), "messages": [{"role": "user", "content": "x" * (3 << 20)}]}
    assert call(client, CHAT, big, key=key)["choices"]
    if lan:
        assert call(client + "/variants", CHAT, {**big, "model": A + ":high"}, key=key)["choices"]
    overflow = call(client, CHAT, {**chat(A), "messages": [{"role": "user", "content": "overflow"}]}, key=key, expected=400)
    assert overflow["error"]["type"] == "exceed_context_size_error" and overflow["error"]["n_ctx"] == 4096
    if lan:
        assert overflow["error"]["code"] == "context_length_exceeded" and "models" not in json.dumps(overflow)
        native = call(client + "/opencode", CHAT, {**chat(A + ":high"), "messages": [{"role": "user", "content": "overflow"}]}, key=key, expected=400)
        assert native == overflow
    ollama = {"model": A, "messages": [{"role": "user", "content": "overflow"}], "stream": False}
    assert isinstance(call(client, "/api/chat", ollama, key=key, expected=400)["error"], str)
    # Ollama clients read error as a string, also when a stream breaks.
    assert call(client, "/api/show", {"model": "missing-model"}, key=key, expected=404) in (
        {"error": "model 'missing-model' not found"},
        {"error": "model not available"},
    )
    with call(client, "/api/chat", {**ollama, "stream": True, "messages": [{"role": "user", "content": "break"}]}, key=key, stream=True) as r:
        lines = [json.loads(line) for line in r if line.strip()]
    assert lines[-1] == {"error": "inference request failed"} and not any(row.get("done") for row in lines), lines
    if not lan:
        assert call(base, "/api/chat", {**ollama, "model": "missing-model"}, expected=404) == {"error": "model not available"}


def device_page(peer):
    # A UDP connect selects the outgoing interface without sending a packet.
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as route:
        route.connect((str(peer), 9))
        host = route.getsockname()[0]
    if host == str(peer):
        raise ValueError("the test needs a separate device")
    path = "/" + secrets.token_urlsafe(24)

    class Page(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass  # Do not log the access URL.

        def do_GET(self):
            if self.path != path or self.headers.get("Host") != self.server.authority:
                return self.send_error(404)
            self.send_response(200)
            self.send_header("Cache-Control", "no-store")
            self.send_header("Referrer-Policy", "no-referrer")
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.end_headers()
            self.wfile.write(self.server.page)

        def do_POST(self):
            if self.path != path + "/pass" or self.headers.get("Origin") != "http://" + self.server.authority:
                return self.send_error(404)
            self.send_response(204)
            self.end_headers()
            self.server.passed = True

    class DeviceServer(HTTPServer):
        passed = False

        def verify_request(self, connection, address):
            connection.settimeout(5)
            return address[0] == str(peer)

    server = DeviceServer((host, 0), Page)
    server.authority = f"{host}:{server.server_port}"
    server.url = "http://" + server.authority + path
    return server


def check_device(base, server):
    state = call(base, "/lmm/sharing", {"enabled": True, "models": [A]}, method="PUT")
    try:
        gateway = "http://" + server.server_address[0] + ":" + base.rsplit(":", 1)[1]
        assert gateway in state["addresses"], state["errors"]
        key = call(base, "/lmm/sharing/key/reveal", {})["key"]
        template = (HERE / "device.html").read_text()
        server.page = template.replace("GATEWAY_URL", gateway).replace("TEMP_KEY", key).replace("MODEL_ID", A).encode()
        print("请在指定的家庭设备打开以下链接，10 分钟内有效", server.url, flush=True)
        server.timeout = 1
        deadline = time.monotonic() + 600
        while not server.passed:
            if time.monotonic() >= deadline:
                raise TimeoutError("independent device did not complete the test")
            server.handle_request()
    finally:
        call(base, "/lmm/sharing", {"enabled": False}, method="PUT")


def check_engine_levels(base):
    """A model that is only a name or a folder to us: its engine's description says which levels it takes."""
    row = next(m for m in call(base, "/v1/models")["data"] if m["id"] == MUSE)
    assert row["supported_reasoning_efforts"] == ["low", "medium", "high", "xhigh"]
    assert next(m for m in call(base, "/lmm/library")["models"] if m["id"] == MUSE)["size_bytes"] == 3 << 20
    # The level itself and nothing else: this engine has no template arguments.
    for level in ("low", "xhigh"):
        assert call(base, CHAT, {**chat(MUSE), "reasoning_effort": level})["seen"] == {"reasoning_effort": level}
    asked = {**chat(MUSE), "max_tokens": 16, "thinking": {"type": "adaptive"}, "output_config": {"effort": "medium"}}
    call(base, "/v1/messages", asked)
    call(base, f"/lmm/models/{MUSE}/unload", {})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--device", type=ipaddress.IPv4Address, help="private IPv4 address of an authorized test device")
    mode.add_argument("--lan", action="store_true", help="briefly share the fake models with a random key")
    parser.add_argument("--opencode", type=Path, help="with --lan, also run an isolated OpenCode 2.5 client")
    parser.add_argument("--pair", action="store_true", help="with --lan, test a second Manager through disconnect and revocation")
    args = parser.parse_args()
    if args.pair and (not args.lan or args.opencode):
        parser.error("--pair requires --lan without --opencode")
    if args.opencode and not args.lan:
        parser.error("--opencode requires --lan")
    private = ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")
    if args.device and not any(args.device in ipaddress.ip_network(net) for net in private):
        parser.error("the device must have a private LAN address")
    page = device_page(args.device) if args.device else nullcontext()
    with page as server, tempfile.TemporaryDirectory() as temp:
        origins = ["http://" + server.authority] if server else []
        root = Path(temp)
        models = root / "models"
        models.mkdir()
        for name in ("tiny-test", "second-test", "private-test"):
            shutil.copy(HERE / "tiny-test-Q4_K_M.gguf", models / f"{name}-Q4_K_M.gguf")
        if args.lan:
            template_model(models / "tiny-test-Q4_K_M.gguf", "{% if enable_thinking and reasoning_effort not in ('xhigh','high','low','off') %}")
            template_model(models / "second-test-Q4_K_M.gguf", "{% if enable_thinking %}")
        # Use the built-in manifest, not a user manifest granted a test exception.
        if os.name == "nt":
            engine = root / "llama-server.exe"
            shutil.copy(HERE / "fake-engine", root / "fake-engine")
            subprocess.run(["rustc", HERE / "windows-engine.rs", "-o", engine], check=True)
        else:
            engine = root / "llama-server"
            shutil.copy(HERE / "fake-engine", engine)
        # An engine the user described themselves, with a model that is a folder of its own kind.
        muse = root / ("muse-inference" + engine.suffix)
        shutil.copy(engine, muse)
        muse.chmod(0o755)
        (root / "engines").mkdir()
        (root / "engines/muse-inference.toml").write_text('''id = "muse-inference"
name = "muse-inference"
executable = "muse-inference"
formats = ["remote"]
health_path = "/health"
api = ["openai"]
args = ["{model_name}", "--port", "{port}"]
''')
        (root / "export").mkdir()
        (root / "export/model.pte").write_bytes(bytes(3 << 20))
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        base = f"http://127.0.0.1:{port}"
        (root / "config.toml").write_text(f'''bind = "0.0.0.0"
gateway_port = {port}
model_dirs = ["{models.as_posix()}"]
probe_ports = []
cors_origins = {json.dumps(origins)}
open_webui_db = "{root.as_posix()}/missing.db"
cindy_db = "{root.as_posix()}/missing-cindy.db"
[residency]
switch_wait_secs = 1
[engine_paths]
llamacpp = "{root.as_posix()}/not-yet-configured"
muse-inference = "{muse.as_posix()}"
[[custom_models]]
id = "{MUSE}"
engine = "muse-inference"
model_ref = "{(root / 'export').as_posix()}"
''')
        env = os.environ.copy()
        for name in ("HOME", "LMM_CONFIG_DIR", "XDG_CONFIG_HOME"):
            env[name] = temp
        env.update(HF_HUB_CACHE=str(root / "hf-cache"), LLAMA_CACHE=str(root / "llama-cache"))
        if args.opencode:
            env["LMM_SMOKE_CAPTURE"] = str(root / "requests.jsonl")
        proc = subprocess.Popen([MODELD], env=env)
        try:
            for _ in range(150):
                if proc.poll() is not None:
                    raise RuntimeError("modeld stopped during startup")
                try:
                    call(base, "/lmm/status")
                    break
                except error.URLError:
                    time.sleep(0.1)
            else:
                raise TimeoutError("modeld startup")
            call(base, "/lmm/engines/llamacpp/path", {"path": str(engine)}, method="PUT")
            assert not (root / "engines/llamacpp.toml").exists()
            try:
                if server:
                    check_device(base, server)
                elif args.opencode:
                    from opencode_remote import check_remote
                    check_remote(base, root, args.opencode.resolve())
                else:
                    check_folders(base, root)
                    check_sync(base, root)
                    exercise(base, args.lan, (root, env) if args.pair else None)
                    if os.name == "nt" and args.lan:
                        # Terminate only our isolated manager, while the wrapper
                        # and its Python child are still serving the test model.
                        engine_port = call(base, f"/lmm/models/{B}")["instance"]["port"]
                        engine_url = f"http://127.0.0.1:{engine_port}"
                        assert call(engine_url, "/health")["status"] == "ok"
                        proc.kill()
                        proc.wait(timeout=10)
                        for _ in range(50):
                            with socket.socket() as probe:
                                probe.settimeout(0.2)
                                if probe.connect_ex(("127.0.0.1", engine_port)) != 0:
                                    break
                            time.sleep(0.1)
                        else:
                            raise AssertionError("test engine outlived the Windows manager")
            finally:
                # Windows terminate() bypasses modeld's graceful shutdown. Wait
                # for the fixture executable to exit before removing its folder.
                if proc.poll() is None:
                    for row in call(base, "/api/ps")["models"]:
                        if row["model"] in (A, B):
                            call(base, f"/lmm/models/{row['model']}/unload", {})
        finally:
            proc.terminate()
            proc.wait(timeout=15)
    print("Gateway regression passed")


if __name__ == "__main__":
    main()
