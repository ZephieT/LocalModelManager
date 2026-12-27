#!/usr/bin/env python3
"""Updates the real desktop app in place, from download to restart, on Linux.

  tools/smoke/updater.py

Builds the desktop shell (old identifier, current, "9.0.0"), signs the last
one with a throw-away key and serves it from this machine. Then it drives the app's own
page: the theme saved under the old identifier is still there, a package with a wrong
signature is refused, and the update waits for a running answer before it restarts.
Quitting while it waits installs nothing, and "don't wait" cuts the answer off at once.
A fourth build keeps the public key from tauri.conf.json and refuses the throw-away one.

Everything runs in a temporary folder with the fake engine. Needs webkit2gtk-4.1,
WebKitWebDriver (webkit2gtk-driver), xvfb and the Tauri CLI (`cargo tauri`, or TAURI_CLI).
What it can't show: replacing a .app on a Mac and running the Windows installer. Not run in CI.
"""

import hashlib
import http.client
import http.server
import json
import os
import pathlib
import shlex
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parents[1]
TARGET = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target"))
MODEL = "tiny-test-q4_k_m"
ELEMENT = "element-6066-11e4-a52e-4f735466cecf"


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def request(url, body=None, method=None, timeout=60):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(url, data, {"Content-Type": "application/json"}, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return r.status, json.loads(r.read() or b"null")
    except urllib.error.HTTPError as e:
        return e.code, json.loads(e.read() or b"null")


def wait(what, fn, limit=30):
    end = time.time() + limit
    while True:
        try:
            if value := fn():
                return value
        except (OSError, RuntimeError, KeyError, IndexError):
            pass
        if time.time() > end:
            raise SystemExit(f"FAIL: timed out waiting for {what}")
        time.sleep(0.1)


def check(what, ok, detail=""):
    if not ok:
        raise SystemExit(f"FAIL: {what} {detail}")
    print(f"ok: {what}", flush=True)


class Page:
    """The app under WebDriver."""

    def __init__(self, driver, binary):
        self.driver = driver
        caps = {"capabilities": {"alwaysMatch": {"webkitgtk:browserOptions": {"binary": str(binary)}}}}
        status, answer = request(f"{driver}/session", caps)
        if status != 200:
            raise SystemExit(f"FAIL: cannot start {binary}: {answer}")
        self.session = f"{driver}/session/{answer['value']['sessionId']}"
        self.js("return 1")

    def js(self, script):
        status, answer = request(f"{self.session}/execute/sync", {"script": script, "args": []})
        if status != 200:
            raise RuntimeError(answer)
        return answer["value"]

    def click(self, selector):
        self.js(f"document.querySelector({json.dumps(selector)}).click()")

    def text(self):
        return self.js("return document.querySelector('#update-result').textContent")

    def said(self, text, limit=30):
        wait(f'"{text}" on the page', lambda: text in self.text(), limit)

    def close(self):
        try:
            request(self.session, method="DELETE")
        except OSError:
            pass


def main():
    work = pathlib.Path(tempfile.mkdtemp(prefix="lmm-updater-"))
    children = []
    try:
        run(work, children)
    finally:
        for child in reversed(children):
            child.terminate()
        # The app restarted itself, so it isn't our child any more.
        subprocess.run(["pkill", "-f", str(work)], check=False)
        time.sleep(1)
        shutil.rmtree(work, ignore_errors=True)


def run(work, children):
    served, home, cfg = work / "served", work / "home", work / "config"
    for d in (served, home, cfg / "models", cfg / "engines"):
        d.mkdir(parents=True)
    cli = shlex.split(os.environ.get("TAURI_CLI", "cargo tauri"))
    key = work / "test.key"
    subprocess.run([*cli, "signer", "generate", "--ci", "-p", "test", "-w", str(key)], check=True, capture_output=True)
    site = f"http://127.0.0.1:{free_port()}"
    updater = {"pubkey": key.with_suffix(".key.pub").read_text().strip(), "endpoints": [f"{site}/latest.json"], "dangerousInsecureTransportProtocol": True}

    def build(name, updater=updater, **overrides):
        print(f"building {name}", flush=True)
        config = json.dumps({**overrides, "plugins": {"updater": updater}})
        cargo = ["cargo", "build", "-q", "--locked", "-p", "local-model-manager-app"]
        subprocess.run(cargo, cwd=REPO, env={**os.environ, "TAURI_CONFIG": config}, check=True)
        shutil.copy2(TARGET / "debug/local-model-manager", work / name)
        return work / name

    old = build("old", identifier="dev.localmodelmanager.app")
    new = build("LMM-9.0.0", version="9.0.0")
    app = build("LMM.AppImage")
    shipped = build("shipped", {k: v for k, v in updater.items() if k != "pubkey"})
    app_hash, new_hash = (hashlib.sha256(p.read_bytes()).hexdigest() for p in (app, new))
    shutil.move(new, served / "app")

    def publish(announced, signed):
        """latest.json offers `announced` with a signature made for `signed`."""
        env = {**os.environ, "TAURI_SIGNING_PRIVATE_KEY_PATH": str(key), "TAURI_SIGNING_PRIVATE_KEY_PASSWORD": "test"}
        subprocess.run([*cli, "signer", "sign", "--app-version", signed, str(served / "app")], env=env, check=True, capture_output=True)
        entry = {"url": f"{site}/app", "signature": (served / "app.sig").read_text().strip()}
        (served / "latest.json").write_text(json.dumps({"version": announced, "platforms": {"linux-x86_64": entry}}))

    class Quiet(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *args):
            super().__init__(*args, directory=str(served))

        def log_message(self, *args):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", int(site.rsplit(":", 1)[1])), Quiet)
    threading.Thread(target=server.serve_forever, daemon=True).start()

    port = free_port()
    base = f"http://127.0.0.1:{port}"
    shutil.copy(HERE / "tiny-test-Q4_K_M.gguf", cfg / "models")
    shutil.copy(HERE / "fake.toml", cfg / "engines")
    engine = work / "fake-engine"
    shutil.copy2(HERE / "fake-engine", engine)
    engine.chmod(0o755)
    (cfg / "config.toml").write_text(f'gateway_port = {port}\nmodel_dirs = ["{cfg}/models"]\nprobe_ports = []\n[engine_paths]\nfake = "{engine}"\n')

    display = f":{90 + os.getpid() % 100}"
    env = {k: v for k, v in os.environ.items() if not k.startswith("XDG_") and k.lower() not in ("http_proxy", "https_proxy", "all_proxy")}
    env.update(HOME=str(home), LMM_CONFIG_DIR=str(cfg), DISPLAY=display, TAURI_WEBVIEW_AUTOMATION="true", APPIMAGE=str(app))
    env.update(HF_HUB_CACHE=str(work / "hf"), LLAMA_CACHE=str(work / "llama"), WEBKIT_DISABLE_COMPOSITING_MODE="1")
    children.append(subprocess.Popen(["Xvfb", display, "-screen", "0", "1280x900x24"], stderr=subprocess.DEVNULL))
    driver_port = free_port()
    driver = f"http://127.0.0.1:{driver_port}"
    children.append(subprocess.Popen(["WebKitWebDriver", f"--port={driver_port}"], env=env, stdout=(work / "driver.log").open("w"), stderr=subprocess.STDOUT))
    wait("WebKitWebDriver", lambda: request(f"{driver}/status")[0] == 200)

    # 1. The theme chosen in 1.1.1 lives in the old identifier's web view storage.
    page = Page(driver, old)
    wait("the page", lambda: page.js("return typeof status === 'object' && !!status"))
    page.js("localStorage.setItem('theme', 'dark')")
    time.sleep(2)  # WebKit writes localStorage a moment later.
    page.close()
    settings = cfg / "settings.json"
    theme = lambda: json.loads(settings.read_text()).get("ui", {}).get("theme") if settings.exists() else None
    check("the old version kept the theme out of settings.json", theme() is None)
    wait("the old app to exit", lambda: subprocess.run(["pgrep", "-f", str(old)], capture_output=True).returncode != 0)

    page = Page(driver, app)
    wait("the theme in settings.json", lambda: theme() == "dark")
    check("the theme survives the new identifier", page.js("return document.documentElement.dataset.theme") == "dark")

    # 2. A package signed for another version is refused, whatever latest.json says.
    page.js("location.hash = '#system'")
    publish("9.0.0", signed="8.0.0")
    page.click("#check-update")
    page.said("发现新版本 v9.0.0")
    page.click("#update-go")
    page.said("没有通过签名校验")
    check("a signature made for another version is refused", hashlib.sha256(app.read_bytes()).hexdigest() == app_hash)

    publish("9.0.0", signed="9.0.0")
    page.click("#update-go")
    page.said("v9.0.0 已下载，签名校验通过")
    check("the signed package is downloaded", page.text())

    # 3. A running answer finishes; new requests are turned away meanwhile.
    chat = {"model": MODEL, "stream": True, "max_tokens": 150, "messages": [{"role": "user", "content": "hi"}]}

    def stream(tokens):
        """An answer that runs on while the update is asked for: its text so far, and the thread that reads it."""
        answer = {"text": ""}

        def read():
            body = json.dumps({**chat, "max_tokens": tokens}).encode()
            req = urllib.request.Request(f"{base}/v1/chat/completions", body, {"Content-Type": "application/json"})
            try:
                with urllib.request.urlopen(req, timeout=60) as r:
                    for line in r:
                        answer["text"] += line.decode()
            except (OSError, http.client.HTTPException):
                pass  # cut off

        reader = threading.Thread(target=read)
        reader.start()
        wait("the first tokens", lambda: "tok1 " in answer["text"])
        return answer, reader

    def install(page):
        page.click("#update-go")
        wait("the question", lambda: page.js("return !document.querySelector('#ask').classList.contains('hidden')"))
        page.click("#ask-buttons .primary")
        page.said("还有 1 个回答没结束")

    def download(page):
        page.js("location.hash = '#system'")
        page.click("#check-update")
        page.said("发现新版本")
        page.click("#update-go")
        page.said("已下载，签名校验通过")

    log = cfg / "logs/app.log"
    # Quitting meanwhile calls it off: the answer ends with the app, and that isn't the moment to install.
    _, reader = stream(3000)
    install(page)
    asked = time.time()
    subprocess.run(["kill", pid_of(app)], check=True)
    wait("the app to quit", lambda: pid_of(app) is None, 15)
    print(f"    quit after {time.time() - asked:.1f} s")
    reader.join(10)
    page.close()
    time.sleep(3)
    check("quitting while it waits installs nothing and stays quit", pid_of(app) is None and hashlib.sha256(app.read_bytes()).hexdigest() == app_hash)
    check("nothing is reported as failed later", not (cfg / "update.json").exists() and "installing update" not in log.read_text())

    page = Page(driver, app)
    download(page)
    answer, reader = stream(150)
    before = pid_of(app)
    install(page)
    status, refused = request(f"{base}/v1/chat/completions", {**chat, "stream": False})
    check("a new request is told to try again", status == 503 and refused["error"]["code"] == "updating", refused)
    check("reading the model list still works", request(f"{base}/v1/models")[0] == 200)
    reader.join(60)
    check("the running answer finished", answer["text"].rstrip().endswith("data: [DONE]") and "tok149 " in answer["text"])

    # 4. The app is replaced, starts again by itself and knows it.
    wait("the restart", lambda: "to 9.0.0 is installed" in log.read_text())
    wait("the gateway of the new version", lambda: request(f"{base}/lmm/status")[0] == 200)
    check("the program was replaced", hashlib.sha256(app.read_bytes()).hexdigest() == new_hash)
    check("another process runs", pid_of(app) not in (None, before))
    check("settings survived", theme() == "dark" and not (cfg / "update.json").exists())
    check("the models were stopped before the restart", request(f"{base}/lmm/models")[1] and "stopping models" in log.read_text())
    check("the new version answers", request(f"{base}/v1/chat/completions", {**chat, "stream": False})[0] == 200)
    page.close()

    # 5. "Don't wait" means it: the answer is cut off and the app restarts right away.
    subprocess.run(["kill", pid_of(app)], check=True)
    wait("the app to quit", lambda: pid_of(app) is None, 15)
    publish("9.0.1", signed="9.0.1")
    page = Page(driver, app)
    download(page)
    answer, reader = stream(3000)
    before = pid_of(app)
    install(page)
    asked = time.time()
    page.click("#update-go")
    wait("the restart", lambda: pid_of(app) not in (None, before) and request(f"{base}/lmm/status")[0] == 200, 12)
    reader.join(5)
    check("without waiting it restarts at once", not reader.is_alive() and "[DONE]" not in answer["text"], f"after {time.time() - asked:.1f} s")
    print(f"    restarted after {time.time() - asked:.1f} s")
    page.close()

    # 6. With the key a release ships with, only its owner's packages are taken.
    subprocess.run(["kill", pid_of(app)], check=True)
    wait("the app to quit", lambda: pid_of(app) is None, 15)
    publish("9.0.2", signed="9.0.2")
    page = Page(driver, shipped)
    page.js("location.hash = '#system'")
    page.click("#check-update")
    page.said("发现新版本 v9.0.2")
    page.click("#update-go")
    page.said("没有通过签名校验")
    check("the key in tauri.conf.json is in use and refuses a package signed with another one", True)
    page.close()
    print("all passed")


def pid_of(app):
    found = subprocess.run(["pgrep", "-o", "-f", f"^{app}"], capture_output=True, text=True).stdout.split()
    return found[0] if found else None


if __name__ == "__main__":
    if sys.platform != "linux":
        sys.exit("runs on Linux only")
    main()
