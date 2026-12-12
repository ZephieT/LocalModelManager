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
import subprocess
import tempfile
import time
from urllib import error, request

HERE = Path(__file__).resolve().parent
MODELD = HERE.parents[1] / "target/debug/modeld"
A = "tiny-test-q4_k_m"
B = "second-test-q4_k_m"
CHAT = "/v1/chat/completions"
HTTP = request.build_opener(request.ProxyHandler({}))


def call(base, path, data=None, *, key=None, method=None, expected=200, stream=False):
    headers = {"Content-Type": "application/json"}
    if key:
        headers["Authorization"] = f"Bearer {key}"
    body = None if data is None else json.dumps(data).encode()
    req = request.Request(base + path, data=body, headers=headers, method=method)
    try:
        response = HTTP.open(req, timeout=12)
    except error.HTTPError as exc:
        response = exc
    if stream:
        return response
    with response:
        assert response.status == expected, (path, response.status)
        return json.load(response) if "json" in response.headers.get_content_type() else None


def chat(model):
    return {"model": model, "messages": [{"role": "user", "content": "hi"}]}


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
    original["providers"]["lmm"]["name"] = "Manual edit"
    destination.write_text(json.dumps(original))
    assert call(base, endpoint)["state"] == "modified"
    unrelated = root / "compaction.json"
    unrelated.write_text("{")
    assert not call(base, endpoint, {"auto_sync": False}, method="PUT")["auto_sync"]
    assert unrelated.read_text() == "{" and not (root / "opencode-sync.json").exists()
    assert json.loads(destination.read_text()) == original
    unrelated.unlink()


def exercise(base, lan):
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
        call(client, "/v1/models", expected=401)
        call(client, "/lmm/status", key=key, expected=404)
        call(client, "/lmm/model-dirs", key=key, expected=404)
        call(client, "/lmm/engines/llamacpp/path", {"path": ""}, method="PUT", key=key, expected=404)
        call(client, "/lmm/engines/test", {}, key=key, expected=404)
        assert {m["id"] for m in call(client, "/v1/models", key=key)["data"]} == {A, B}
        call(client, CHAT, chat("private-test-q4_k_m"), key=key, expected=404)
        call(client, CHAT, {**chat(A), "extra_args": []}, key=key, expected=400)

    with call(client, CHAT, {**chat(A), "stream": True, "max_tokens": 70}, key=key, stream=True) as response:
        assert response.status == 200
        parts = 0
        for line in response:
            if b"[DONE]" in line:
                break
            if b'"content"' in line:
                parts += 1
                if parts == 3:
                    busy = call(client, CHAT, chat(B), key=key, expected=409)
                    assert busy["error"]["type"] == "model_busy"
                    call(base, f"/lmm/models/{A}/unload", {}, expected=409)
        else:
            raise AssertionError("stream ended without [DONE]")
        assert parts == 70

    configured = next(f for f in call(base, "/lmm/model-dirs")["folders"] if f["source"] == "folder")
    active = call(base, "/lmm/model-dirs", {"action": "pause", "path": configured["path"]}, expected=409)
    assert active["error"]["code"] == "in_use"
    call(base, f"/lmm/models/{B}/load", {"params": {"ctx_size": -1}}, expected=409)
    budget = call(base, f"/lmm/models/{B}/load", {"params": {"ctx_size": 1_000_000_000}}, expected=409)
    assert budget["error"]["type"] == "not_enough_memory"
    assert call(base, "/api/ps")["models"][0]["model"] == A
    assert call(client, CHAT, chat(B), key=key)["choices"]
    if lan:
        call(client, CHAT, chat("fake-upstream"), key=key, expected=404)
        assert call(client, "/v1/messages", chat(B), key=key)["content"]
        assert call(client, "/api/chat", {**chat(B), "stream": False}, key=key)["done"]
        call(base, "/lmm/sharing", {"enabled": True, "models": [A]}, method="PUT")
        assert not call(client, "/api/ps", key=key)["models"]
        call(client, CHAT, chat(B), key=key, expected=404)
        call(base, "/lmm/sharing/key/rotate", {})
        call(client, "/v1/models", key=key, expected=401)
        call(base, "/lmm/sharing", {"enabled": False}, method="PUT")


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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--device", type=ipaddress.IPv4Address, help="private IPv4 address of an authorized test device")
    mode.add_argument("--lan", action="store_true", help="briefly share the fake models with a random key")
    args = parser.parse_args()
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
        # Use the built-in manifest, not a user manifest granted a test exception.
        shutil.copy(HERE / "fake-engine", root / "llama-server")
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        base = f"http://127.0.0.1:{port}"
        (root / "config.toml").write_text(f'''bind = "0.0.0.0"
gateway_port = {port}
model_dirs = ["{models}"]
probe_ports = []
cors_origins = {json.dumps(origins)}
open_webui_db = "{root}/missing.db"
[engine_paths]
llamacpp = "{root}/not-yet-configured"
''')
        env = os.environ.copy()
        for name in ("HOME", "LMM_CONFIG_DIR", "XDG_CONFIG_HOME"):
            env[name] = temp
        env.update(HF_HUB_CACHE=str(root / "hf-cache"), LLAMA_CACHE=str(root / "llama-cache"))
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
            call(base, "/lmm/engines/llamacpp/path", {"path": str(root / "llama-server")}, method="PUT")
            assert not (root / "engines/llamacpp.toml").exists()
            if server:
                check_device(base, server)
            else:
                check_folders(base, root)
                check_sync(base, root)
                exercise(base, args.lan)
        finally:
            proc.terminate()
            proc.wait(timeout=15)
    print("Gateway regression passed")


if __name__ == "__main__":
    main()
