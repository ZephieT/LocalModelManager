#!/usr/bin/env python3
"""Tries an in-app update on a Mac without touching the installed app or its settings.

  tools/release/try_update.py           # someone clicks through it
  tools/release/try_update.py --auto    # the test build clicks by itself

Builds this version and a "9.0.0" of it, signs the second with a throw-away key, serves
it from this Mac and opens the first. Someone then clicks through the update in the test
window; the script waits for the restart and checks the result. The test copy has its own
identifier, config folder and port, and is removed at the end. Takes two app builds.

With `--port 11500`, the port 1.1 used, and the installed app closed, it also shows
whether the theme chosen in 1.1 comes along under a new identifier. Only a copy is read.
"""

import argparse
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

# Added to the page of the test build by --auto: the clicks a person would make.
AUTOPILOT = """
(async () => {
  const first = await updateCommand("update_state").catch(() => null);
  if (!first || first.last) return;
  const pause = (ms) => new Promise((r) => setTimeout(r, ms));
  const shown = async (find) => { for (;;) { const el = find(); if (el && !el.closest(".hidden")) return el; await pause(200); } };
  await pause(4000);
  location.hash = "#system";
  (await shown(() => $("#check-update"))).click();
  for (const label of ["下载更新", "重启并更新"]) (await shown(() => $("#update-go").textContent === label && $("#update-go"))).click();
  (await shown(() => $("#ask-buttons .primary"))).click();
})();
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--auto", action="store_true", help="click through the update without a person")
    parser.add_argument("--port", type=int, help="gateway port of the test copy, free by default")
    args = parser.parse_args()
    if sys.platform != "darwin":
        sys.exit("runs on a Mac only")
    # In the home folder, so the app is on the same volume as a normal install.
    work = pathlib.Path(tempfile.mkdtemp(prefix="lmm-update-test-", dir=pathlib.Path.home()))
    try:
        run(work, args)
    finally:
        subprocess.run(["launchctl", "unsetenv", "LMM_CONFIG_DIR"], check=False)
        for pid in pids(work):
            os.kill(pid, signal.SIGTERM)
        time.sleep(3)
        subprocess.run(["git", "worktree", "remove", "--force", str(work / "source")], cwd=REPO, check=False, capture_output=True)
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


def run(work, args):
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

    shell, target = SHELL, pathlib.Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target"))
    if args.auto:
        source = work / "source"
        subprocess.run(["git", "worktree", "add", "-q", "--detach", str(source)], cwd=REPO, check=True)
        with (source / "ui/js/update.js").open("a") as page:
            page.write(AUTOPILOT)
        shell = source / "app/src-tauri"

    # As docs/RELEASE.md builds a release: the signing script refuses a program with the home folder in it.
    env = {**os.environ, "CARGO_TARGET_DIR": str(target)}
    env.setdefault("RUSTFLAGS", f"--remap-path-prefix={pathlib.Path.home()}=/build")

    def build(**version):
        config = {"productName": NAME, "identifier": IDENTIFIER, "plugins": {"updater": updater}, **version}
        subprocess.run([*cli, "build", "--bundles", "app", "--config", json.dumps(config)], cwd=shell, env=env, check=True)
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

    (cfg / "config.toml").write_text(f"gateway_port = {args.port or free_port()}\nprobe_ports = []\n")
    # The updated app is started by launchd, which only passes on its own environment.
    subprocess.run(["launchctl", "setenv", "LMM_CONFIG_DIR", str(cfg)], check=True)
    subprocess.run(["open", "-n", str(app)], check=True)
    if not args.auto:
        print("\nIn the window that just opened: 本机状态 → 检查更新 → 下载更新 → 重启并更新 → 重启并更新\n", flush=True)

    log = cfg / "logs/app.log"
    end = time.time() + 600
    while not (log.exists() and "to 9.0.0 is" in log.read_text()):
        if time.time() > end:
            sys.exit("FAIL: no restart within 10 minutes; the log ends with:\n" + (log.read_text()[-2000:] if log.exists() else "(no log)"))
        time.sleep(1)
    time.sleep(3)
    settings = cfg / "settings.json"
    print(f"info: copied={'copied the web view storage' in log.read_text()}")
    print(f"info: theme={(json.loads(settings.read_text()).get('ui') or {}).get('theme') if settings.exists() else None}")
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
