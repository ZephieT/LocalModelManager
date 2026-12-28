"""Exercise OpenCode's real credential, discovery and inference paths via gateway.py --lan --opencode."""

import base64
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import time
from urllib import error, request

from gateway import A, B, HTTP, call, check_discovery


def check_remote(base, root, executable):
    state = call(base, "/lmm/sharing", {"enabled": True, "models": [A, B]}, method="PUT")
    assert state["addresses"], state["errors"]
    remote = state["addresses"][0]
    key = call(base, "/lmm/sharing/key/reveal", {})["key"]
    check_discovery(base, remote, key)
    try:
        for provider in ("litellm", "lmm-remote"):
            check_provider(base, root, executable, remote, key, provider)
    finally:
        call(base, "/lmm/sharing", {"enabled": False}, method="PUT")


def check_provider(base, root, executable, remote, key, provider):
    native = provider == "litellm"
    home = root / provider
    config = home / ".config/opencode"
    config.mkdir(parents=True)
    if native:
        (config / "opencode.json").write_text(json.dumps({"experimental": {"litellm": True}}))
    else:
        (config / "plugins").mkdir()
        plugin = Path(__file__).resolve().parents[1] / "opencode/lmm-remote.js"
        shutil.copy(plugin, config / "plugins")
    env = dict(os.environ, HOME=str(home), USERPROFILE=str(home),
               XDG_DATA_HOME=str(home / "data"), XDG_CACHE_HOME=str(home / "cache"),
               XDG_STATE_HOME=str(home / "state"), OPENCODE_DISABLE_AUTOUPDATE="1",
               OPENCODE_PASSWORD=secrets.token_hex(20), NO_PROXY="*")
    for name in ("XDG_CONFIG_HOME", "OPENCODE_CONFIG", "OPENCODE_CONFIG_DIR", "OPENCODE_CONFIG_CONTENT", "OPENCODE_FLAGS",
                 "LITELLM_API_KEY", "LITELLM_PROXY_API_KEY", "LITELLM_BASE_URL", "LITELLM_PROXY_URL"):
        env.pop(name, None)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    server = f"http://127.0.0.1:{port}"
    auth = base64.b64encode(("opencode:" + env["OPENCODE_PASSWORD"]).encode()).decode()

    def api(path, data=None):
        req = request.Request(server + path, data=None if data is None else json.dumps(data).encode(),
                              headers={"Authorization": "Basic " + auth, "Content-Type": "application/json"})
        with HTTP.open(req, timeout=12) as res:
            return json.loads(res.read() or b"null")

    def cli(*args):
        subprocess.run([executable, *args, "--server", server], cwd=home, env=env, timeout=35,
                       stdout=subprocess.DEVNULL, check=True)

    def wait_for(ids):
        deadline = time.monotonic() + 28
        while time.monotonic() < deadline:
            result = api("/api/model")["data"]
            assert key not in str(result)
            models = {m["id"]: m for m in result if m["providerID"] == provider and m["enabled"]}
            if set(models) == ids:
                return models
            time.sleep(0.5)
        raise AssertionError(("OpenCode model list", list(models), ids))

    proc = subprocess.Popen([executable, "serve", "--port", str(port), "--hostname", "127.0.0.1"],
                            env=env, cwd=home, stdout=subprocess.DEVNULL)
    try:
        for _ in range(100):
            try:
                api("/api/model")
                break
            except error.URLError:
                time.sleep(0.2)
        cli("models")
        integration = "/api/integration/" + provider
        method = next(m for m in api(integration)["data"]["methods"] if m["type"] == "key")
        assert method["form"][0]["key"] == "baseURL"
        url = remote + ("/opencode" if native else "/v1")
        api(integration + "/connect/key", {"key": key, "answer": {"baseURL": url}})
        cases = [
            # The trigger is OpenCode's own default for the full context.
            (A, 81920, 65920, ["off", "low", "high", "xhigh"]),
            (B, 51200, 35200, ["off", "on"]),
        ]
        ids = {A, B}
        if native:
            ids.update(f"{model}:{choice}" for model, _, _, variants in cases for choice in variants)
        models = wait_for(ids)
        log = root / "requests.jsonl"
        for model, context, trigger, variants in cases:
            for choice in [*variants, ""]:
                name = model + (f":{choice}" if native and choice else "")
                row = models[name]
                assert row["capabilities"]["tools"] and row["limit"]["context"] == context
                assert ("image" in row["capabilities"]["input"]) == (model == B)
                assert [v["id"] for v in row["variants"]] == ([] if native else variants)
                assert row["limit"].get("input", context) == context
                log.write_text("")
                ref = f"{provider}/{name}" + (f"#{choice}" if choice and not native else "")
                cli("run", "--title", "test", "-m", ref, "hello")
                expected = {"chat_template_kwargs": {"enable_thinking": choice != "off"}} if choice else {}
                if model == A and choice:
                    expected["reasoning_effort"] = choice
                assert [json.loads(line) for line in log.read_text().splitlines()] == [expected], ref
            if native:
                # Check OpenCode's session budget as well as the discovered model.
                latest = api("/api/session?limit=1")["data"][0]["id"]
                budget = api(f"/api/experimental/session/{latest}/context/usage")["data"]["window"]
                assert budget["compactionTrigger"] == trigger, budget
        print(f"OpenCode {provider} received both context sizes and sent all six choices and both defaults.")
        if native:
            # A saved provider URL takes precedence over the URL in the key connection.
            (config / "opencode.json").write_text(json.dumps({
                "experimental": {"litellm": True},
                "providers": {"litellm": {"settings": {"baseURL": url}}},
            }))
            cli("reload")
            log.write_text("")
            cli("run", "--title", "test", "-m", f"{provider}/{B}:on", "hello")
            assert [json.loads(line) for line in log.read_text().splitlines()] == [{"chat_template_kwargs": {"enable_thinking": True}}]
            return
        log.write_text("")
        call(remote, "/api/generate", {"model": B, "prompt": "hello", "think": False, "stream": False}, key=key)
        # Without messages the model is only loaded, so nothing would reach the engine.
        hello = [{"role": "user", "content": "hello"}]
        call(remote, "/api/chat", {"model": A, "messages": hello, "think": "high", "stream": False}, key=key)
        call(remote, "/api/chat", {"model": A, "messages": hello, "think": None, "stream": False}, key=key)
        assert [json.loads(line) for line in log.read_text().splitlines()] == [
            {"chat_template_kwargs": {"enable_thinking": False}},
            {"reasoning_effort": "high", "chat_template_kwargs": {"enable_thinking": True}},
            {},
        ]
        call(base, "/lmm/sharing", {"enabled": True, "models": [B]}, method="PUT")
        wait_for({B})
        call(base, "/lmm/sharing/key/rotate", {})
        call(remote, "/v1/model/info", key=key, expected=401)
        wait_for(set())
        print("Live unsharing and key rotation removed the affected models.")
    finally:
        proc.terminate()
        proc.wait(timeout=15)
