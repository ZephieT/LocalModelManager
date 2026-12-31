#!/usr/bin/env python3
"""Runs the real desktop app on Linux and checks its tray menu, notifications and quitting.

  cargo build -p local-model-manager-app && tools/smoke/desktop.py

Everything runs on a virtual screen with its own D-Bus session, in a temporary folder with
the fake engine, in about 30 seconds. The tray menu is read and clicked over D-Bus, the way
a Linux panel does it. Needs xvfb, dbus (dbus-run-session, dbus-monitor) and gdbus.

What it can't show: how the menu and the notifications look and what the system asks on
macOS and Windows, and the page's switches (tools/ui-test/desktop.test.mjs). Not run in CI.
"""

import ctypes
import json
import os
import pathlib
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request

HERE = pathlib.Path(__file__).resolve().parent
TARGET = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", HERE.parents[1] / "target"))
APP = TARGET / "debug/local-model-manager"
MENU = "/org/ayatana/NotificationItem/tray_icon_tray_app_tray/Menu"
ONE, TWO = "one-q4_k_m", "two-q4_k_m"
WINDOW = "本地模型管理器"


def wait(what, fn, limit=20):
    end = time.time() + limit
    while True:
        try:
            if value := fn():
                return value
        except (OSError, KeyError):
            pass
        if time.time() > end:
            raise SystemExit(f"FAIL: timed out waiting for {what}")
        time.sleep(0.1)


def check(what, ok, detail=""):
    if not ok:
        raise SystemExit(f"FAIL: {what} {detail}")
    print(f"ok: {what}", flush=True)


def alive(pid):
    try:
        return pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0] != "Z"
    except OSError:
        return False


def gdbus(dest, path, method, *args):
    cmd = ["gdbus", "call", "--session", "--timeout", "2", "--dest", dest, "--object-path", path, "--method", method, "--", *args]
    return subprocess.run(cmd, capture_output=True, text=True, check=False).stdout


def bus(method, *args):
    return gdbus("org.freedesktop.DBus", "/org/freedesktop/DBus", f"org.freedesktop.DBus.{method}", *args)


def windows():
    """Titles of the windows on the screen. There is no window manager, so each is a child of the root."""
    x = ctypes.CDLL("libX11.so.6")
    for f in (x.XOpenDisplay, x.XDefaultRootWindow, x.XInternAtom):
        f.restype = ctypes.c_void_p
    x.XOpenDisplay.argtypes = [ctypes.c_char_p]
    display = ctypes.c_void_p(x.XOpenDisplay(None))
    utf8, name = (ctypes.c_void_p(x.XInternAtom(display, a, 0)) for a in (b"UTF8_STRING", b"_NET_WM_NAME"))
    root, parent, count = ctypes.c_ulong(), ctypes.c_ulong(), ctypes.c_uint()
    children = ctypes.POINTER(ctypes.c_ulong)()
    top = ctypes.c_void_p(x.XDefaultRootWindow(display))
    x.XQueryTree(display, top, *map(ctypes.byref, (root, parent, children, count)))
    titles = set()
    # A window that goes away in between would end this process with the default handler.
    ignore = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p)(lambda *_: 0)
    x.XSetErrorHandler(ignore)
    for window in children[: count.value]:
        attributes = (ctypes.c_int * 64)()  # XWindowAttributes; its map_state is 92 bytes in
        x.XGetWindowAttributes(display, ctypes.c_ulong(window), attributes)
        kind, form, n, rest = ctypes.c_ulong(), ctypes.c_int(), ctypes.c_ulong(), ctypes.c_ulong()
        text = ctypes.c_char_p()
        x.XGetWindowProperty(display, ctypes.c_ulong(window), name, ctypes.c_long(0), ctypes.c_long(256), 0, utf8,
                             *map(ctypes.byref, (kind, form, n, rest, text)))
        if text.value and attributes[23] == 2:
            titles.add(text.value.decode())
    x.XCloseDisplay(display)
    return titles


class App:
    def __init__(self, work, port, *args):
        self.base = f"http://127.0.0.1:{port}"
        self.log = open(work / "app.log", "a")
        self.child = subprocess.Popen([APP, *args], stdout=self.log, stderr=self.log)
        self.version = wait("the gateway", lambda: self.api("/lmm/status"))["version"]
        self.name = wait("the tray menu", self.find_menu)

    def api(self, path, body=None):
        data = None if body is None else json.dumps(body).encode()
        request = urllib.request.Request(self.base + path, data, {"Content-Type": "application/json"})
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(request, timeout=30) as r:
            return json.loads(r.read())

    def find_menu(self):
        for name in re.findall(r"'(:[\d.]+)'", bus("ListNames")):
            if f"uint32 {self.child.pid}," in bus("GetConnectionUnixProcessID", name) and self.layout(name):
                return name
        return None

    def layout(self, name=None):
        return gdbus(name or self.name, MENU, "com.canonical.dbusmenu.GetLayout", "0", "-1", "[]")

    def menu(self):
        """{label: entry number} of everything in the menu."""
        entries = re.findall(r"\((\d+), \{([^}]*)\}", self.layout())
        labels = ((number, re.search(r"'label': <'([^']*)'>", props)) for number, props in entries)
        return {label[1].replace("__", "_"): number for number, label in labels if label}

    def click(self, label):
        number = wait(f"“{label}” in the menu", lambda: self.menu().get(label))
        gdbus(self.name, MENU, "com.canonical.dbusmenu.Event", number, "clicked", "<''>", "0")

    def shows(self, *labels):
        try:
            wait(f"{labels} in the menu", lambda: all(l in self.menu() for l in labels))
        except SystemExit as e:
            raise SystemExit(f"{e}; it has {list(self.menu())}") from None

    def engine(self, model):
        """The engine's process id once the model is ready."""
        def ready():
            m = next(m for m in self.api("/lmm/models")["models"] if m["id"] == model)
            return m["instance"] and m["instance"]["state"] == "ready"
        wait(f"{model} to load", ready)
        out = subprocess.run(["pgrep", "-f", f"{model.split('-')[0]}-Q4_K_M.gguf"], capture_output=True, text=True, check=True).stdout
        return int(out.split()[0])

    def ended(self):
        try:
            return self.child.wait(25)
        except subprocess.TimeoutExpired:
            raise SystemExit("FAIL: the app didn't quit") from None


def run(work, children):
    config = pathlib.Path(os.environ["XDG_CONFIG_HOME"])
    folder = config / "local-model-manager"
    for d in (folder / "engines", folder / "models", config / "autostart"):
        d.mkdir(parents=True)
    shutil.copy2(HERE / "fake.toml", folder / "engines")
    for name in ("one", "two"):
        shutil.copy2(HERE / "tiny-test-Q4_K_M.gguf", folder / f"models/{name}-Q4_K_M.gguf")
    # Starts the fake engine, or ends at once while the file "broken" exists.
    broken, engine = work / "broken", work / "engine"
    engine.write_text(f'#!/bin/sh\n[ -e "{broken}" ] && case "$*" in *--port*) echo "engine words"; exit 3;; esac\nexec "{HERE}/fake-engine" "$@"\n')
    engine.chmod(0o755)
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    (folder / "config.toml").write_text(
        f'gateway_port = {port}\nmodel_dirs = [{json.dumps(str(folder / "models"))}]\nprobe_ports = []\n[engine_paths]\nfake = {json.dumps(str(engine))}\n')
    entry = config / "autostart/Local Model Manager.desktop"
    entry.write_text("[Desktop Entry]\nType=Application\nName=Local Model Manager\nExec=/old/place/local-model-manager --hidden\n")
    heard = work / "notifications.log"
    children.append(subprocess.Popen(["stdbuf", "-oL", "dbus-monitor", "--session", "member='Notify'"], stdout=heard.open("w")))

    def told():
        return re.findall(r'string "(模型[^"]*)"', heard.read_text())

    app = App(work, port, "--hidden")
    children.append(app.child)
    time.sleep(1)
    check("--hidden shows no window and loads nothing", WINDOW not in windows() and "没有加载模型" in app.menu(), windows())
    check("the login entry points to this program", f"Exec={APP} --hidden" in entry.read_text(), entry.read_text())
    subprocess.run([APP, "--hidden"], timeout=20, check=False, stdout=app.log, stderr=app.log)
    check("a second start by the login entry changes nothing", WINDOW not in windows())
    app.api(f"/lmm/models/{ONE}/load", {})
    first = app.engine(ONE)
    app.shows(f"{ONE} · 运行中", "卸载", "卸载全部模型", "复制接口地址")
    check("a model loaded on the page is in the menu", "最近使用" not in app.menu(), app.menu())
    app.click("卸载")
    app.shows("没有加载模型", "最近使用", ONE)
    wait("the engine to end", lambda: not alive(first))
    check("a click unloads it and it moves to the recent ones", "卸载全部模型" not in app.menu(), app.menu())
    app.click(ONE)
    app.engine(ONE)
    app.shows(f"{ONE} · 运行中")
    check("a click on a recent model loads it", True)
    app.click("卸载全部模型")
    app.shows("没有加载模型")
    check("all models are unloaded", True)

    broken.touch()
    app.api(f"/lmm/models/{TWO}/load", {})
    wait("a notification", told)
    app.api(f"/lmm/models/{TWO}/load", {})
    time.sleep(1.5)
    check("a failed load is told once", told() == ["模型没有加载成功"] and "engine words" not in heard.read_text(), told())
    # The failed engine of an earlier try is cleared first, which must not count as the end of this one.
    app.click(TWO)
    wait("the dialog about the failed load", lambda: any("没有加载成功" in t for t in windows()))
    check("a failed load from the menu gets a dialog instead", len(told()) == 1, told())
    subprocess.run([APP], timeout=20, check=False, stdout=app.log, stderr=app.log)
    wait("the window after a second start", lambda: WINDOW in windows())
    check("a second start by hand shows the window", True)

    app.api(f"/lmm/models/{ONE}/load", {})
    time.sleep(1.5)
    check("nothing is told while the user looks at the window", len(told()) == 1, told())

    broken.unlink()
    app.api(f"/lmm/models/{ONE}/load", {})
    engine_pid = app.engine(ONE)
    app.click("卸载全部模型并退出")
    check("quitting from the menu ends the app and the engine", app.ended() == 0 and not alive(engine_pid))

    # As at the next login; `kill` and logging out send SIGTERM.
    app = App(work, port, "--hidden")
    children.append(app.child)
    app.api("/v1/chat/completions", {"model": TWO, "messages": [{"role": "user", "content": "hi"}]})
    engine_pid = app.engine(TWO)
    app.child.send_signal(signal.SIGTERM)
    check("SIGTERM ends the hidden app and its engine", app.ended() == 0 and not alive(engine_pid))
    # An update restarts the app with the arguments it had.
    (folder / "update.json").write_text(json.dumps({"from": "0.0.1", "to": app.version}))
    app = App(work, port, "--hidden")
    children.append(app.child)
    app.shows("最近使用", TWO)
    check("the next start offers the model used last", True)
    wait("the window after an update", lambda: WINDOW in windows())
    check("the window opens after an update, although login had started the app hidden", True)
    app.child.send_signal(signal.SIGTERM)
    app.ended()


def main():
    if not APP.is_file():
        raise SystemExit(f"{APP} is missing; run cargo build -p local-model-manager-app first")
    if "LMM_DESKTOP_SMOKE" not in os.environ:
        work = tempfile.mkdtemp(prefix="lmm-desktop-")
        env = {k: v for k, v in os.environ.items() if k != "LMM_CONFIG_DIR"}
        env |= {"LMM_DESKTOP_SMOKE": work, "HOME": work, "XDG_CONFIG_HOME": f"{work}/.config", "XDG_DATA_HOME": f"{work}/data", "XDG_CACHE_HOME": f"{work}/cache"}
        inside = ["dbus-run-session", "--", "xvfb-run", "-a", "-s", "-screen 0 1300x900x24", sys.executable, __file__]
        try:
            with open(f"{work}/session.log", "w") as noise:
                sys.exit(subprocess.run(inside, env=env, stderr=noise, check=False).returncode)
        finally:
            shutil.rmtree(work, ignore_errors=True)
    work, children = pathlib.Path(os.environ["LMM_DESKTOP_SMOKE"]), []
    try:
        run(work, children)
    except SystemExit as e:
        print(e, f"\n--- the app's log\n{(work / 'app.log').read_text()[-4000:]}", flush=True)
        sys.exit(1)
    finally:
        for child in children:
            child.terminate()
            child.wait()


main()
