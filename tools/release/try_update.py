#!/usr/bin/env python3
"""Tries an in-app update on a Mac without touching the installed app or its settings.

  tools/release/try_update.py

Builds this version and a "9.0.0" of it, signs the second with a throw-away key, serves
it from this Mac and opens the first. Someone then clicks through the update in the test
window; the script waits for the restart and checks the result. The test copy has its own
identifier, config folder and port, and is removed at the end. Takes two app builds.
"""

import functools
import http.server
import json
import os
import pathlib
import plistlib
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time

REPO = pathlib.Path(__file__).resolve().parents[2]
SHELL = REPO / "app/src-tauri"
NAME = "LMM Update Test"
IDENTIFIER = "dev.localmodelmanager.updatetest"


def main():
    if sys.platform != "darwin":
        sys.exit("runs on a Mac only")
    # In the home folder, so the app is on the same volume as a normal install.
    work = pathlib.Path(tempfile.mkdtemp(prefix="lmm-update-test-", dir=pathlib.Path.home()))
    try:
        run(work)
    finally:
        subprocess.run(["launchctl", "unsetenv", "LMM_CONFIG_DIR"], check=False)
        for pid in pids(work):
            os.kill(pid, signal.SIGTERM)
        time.sleep(3)
        shutil.rmtree(work, ignore_errors=True)
        for leftover in ("WebKit", "Caches", "HTTPStorages"):
            shutil.rmtree(pathlib.Path.home() / "Library" / leftover / IDENTIFIER, ignore_errors=True)


def pids(work):
    found = subprocess.run(["pgrep", "-f", str(work)], capture_output=True, text=True).stdout.split()
    return [int(p) for p in found if int(p) != os.getpid()]


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def run(work):
    cli = shlex.split(os.environ.get("TAURI_CLI", "cargo tauri"))
    key, served, installed, cfg = work / "test.key", work / "served", work / "installed", work / "config"
    for d in (served, installed, cfg):
        d.mkdir()
    subprocess.run([*cli, "signer", "generate", "--ci", "-p", "test", "-w", str(key)], check=True, capture_output=True)
    site = f"http://127.0.0.1:{free_port()}"
    updater = {
        "pubkey": (work / "test.key.pub").read_text().strip(),
        "endpoints": [f"{site}/latest.json"],
        "dangerousInsecureTransportProtocol": True,
        "requireSignedVersion": True,
    }

    def build(**version):
        config = {"productName": NAME, "identifier": IDENTIFIER, "plugins": {"updater": updater}, **version}
        subprocess.run([*cli, "build", "--bundles", "app", "--config", json.dumps(config)], cwd=SHELL, check=True)
        target = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target"))
        return target / f"release/bundle/macos/{NAME}.app"

    new = work / f"{NAME}.app"
    shutil.copytree(build(version="9.0.0"), new, symlinks=True)
    (work / "conf.json").write_text(json.dumps({"version": "9.0.0", "identifier": IDENTIFIER, "plugins": {"updater": updater}}))
    script = [sys.executable, str(REPO / "tools/release/update_manifest.py"), "--config", str(work / "conf.json"), "--key", str(key)]
    script += ["--mac", str(new), "--out", str(served), "--base-url", site]
    subprocess.run(script, env={**os.environ, "TAURI_SIGNING_PRIVATE_KEY_PASSWORD": "test"}, check=True)
    app = installed / f"{NAME}.app"
    built = build()
    shutil.copytree(built, app, symlinks=True)
    shutil.rmtree(built)

    handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=str(served))
    server = http.server.ThreadingHTTPServer(("127.0.0.1", int(site.rsplit(":", 1)[1])), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()

    (cfg / "config.toml").write_text(f"gateway_port = {free_port()}\nprobe_ports = []\n")
    # The updated app is started by launchd, which only passes on its own environment.
    subprocess.run(["launchctl", "setenv", "LMM_CONFIG_DIR", str(cfg)], check=True)
    subprocess.run(["open", "-n", str(app)], check=True)
    print("\nIn the window that just opened: 本机状态 → 检查更新 → 下载更新 → 重启并更新 → 重启并更新\n", flush=True)

    log = cfg / "logs/app.log"
    end = time.time() + 600
    while not (log.exists() and "to 9.0.0 is" in log.read_text()):
        if time.time() > end:
            sys.exit("FAIL: no restart within 10 minutes; the log ends with:\n" + (log.read_text()[-2000:] if log.exists() else "(no log)"))
        time.sleep(1)
    time.sleep(3)
    version = plistlib.loads((app / "Contents/Info.plist").read_bytes())["CFBundleShortVersionString"]
    signed = subprocess.run(["codesign", "--verify", "--deep", "--strict", str(app)], capture_output=True, text=True)
    marks = subprocess.run(["xattr", "-r", str(app)], capture_output=True, text=True).stdout
    results = {
        "the new version started after the update": "to 9.0.0 is installed" in log.read_text() and version == "9.0.0",
        "it is running": bool(pids(installed)),
        f"its signature is intact {signed.stderr.strip()}": signed.returncode == 0,
        "it has no quarantine mark": "com.apple.quarantine" not in marks,
    }
    for what, ok in results.items():
        print(("ok: " if ok else "FAIL: ") + what)
    if not all(results.values()):
        sys.exit(1)


if __name__ == "__main__":
    main()
