#!/usr/bin/env python3
"""发版前的真机测试：用真的引擎、模型和桌面窗口跑一遍主要功能。只用 Python 标准库，主要给 Mac 用。

    cargo build --release --locked -p modeld -p local-model-manager-app
    python3 tools/smoke/device_test.py              # 全部，约 17 分钟
    python3 tools/smoke/device_test.py --only 16,17 # 只跑几项，编号见 NAMES

不碰正式配置：配置复制到临时目录，端口用 11600 到 11602，结束时核对原件的校验和并删除副本。
已装的 app 会先正常退出，结束后重新打开，并重新加载原来加载着的模型。它正在回答请求时不开始。
不打印任何密钥。结果写到 ~/lmm-device-test/result.md。桌面窗口会弹出来几次，屏幕要亮着、没锁。
"""
import argparse, contextlib, hashlib, http.client, http.server, json, os, pathlib, platform, plistlib, queue, re, shutil
import signal, socket, sqlite3, subprocess, sys, threading, time, traceback, urllib.error, urllib.request

MAC = platform.system() == "Darwin"
HOME = pathlib.Path.home()
ap = argparse.ArgumentParser()
ap.add_argument("--only", default="")
ap.add_argument("--repo", default=str(pathlib.Path(__file__).resolve().parents[2]))
ap.add_argument("--src", default=str(HOME / "Library/Application Support/local-model-manager"))
ap.add_argument("--profile", default="release", choices=["release", "debug"])
ap.add_argument("--installed", default="/Applications/Local Model Manager.app")
ap.add_argument("--no-app", action="store_true", help="跳过桌面窗口部分")
ap.add_argument("--trials", type=int, default=4)
ap.add_argument("--fetch-embedding", action="store_true", help="电脑上没有小嵌入模型时，下载 nomic-embed-text（约 84 MB）到临时目录，测完删掉")
A = ap.parse_args()
ONLY = {int(x) for x in A.only.split(",") if x}
REPO, SRC = pathlib.Path(A.repo), pathlib.Path(A.src)
NOTES = HOME / "lmm-device-test"
NOTES.mkdir(exist_ok=True)
TMP = pathlib.Path("/tmp").resolve()
T, T2, XDG = TMP / "lmm-device-test", TMP / "lmm-device-rename", TMP / "lmm-device-xdg"
PORT, INNER, PORT2, EXT_PORT = 11600, 11601, 11602, 18190
GIB = 1 << 30
B = f"http://127.0.0.1:{PORT}"
T0 = time.time()
LOGIN = HOME / "Library/LaunchAgents/Local Model Manager.plist"  # the user's own login entry, only compared
AGENT = f"gui/{os.getuid()}/lmm-device-test"  # where launchd keeps the test's own entry
results, notes = [], []
children = []          # processes this script started
STATE = {}             # what the installed app was doing before


NAMES = {
    0: "收尾", 1: "带着模型退出", 2: "自动加载时界面马上刷新", 3: "隐藏窗口时不轮询", 8: "主题重开后保持", 9: "旧配置直接能用", 10: "模型文件改名",
    12: "家庭共享上的 Claude Code 请求", 13: "接口和配置版本", 14: "提示缓存的估算", 15: "别的程序里的模型", 16: "切换模型时的启动命令", 17: "自动调参和页面排版",
    18: "取消调参", 19: "调参中途退出", 20: "keep_alive 0", 21: "闲置倒计时和钉住", 22: "换模型时等待", 23: "嵌入接口", 24: "不流式请求的速度", 25: "用量记录",
    32: "嵌入模型和聊天模型同时驻留", 33: "Tailscale 和 IPv6 共享", 34: "配对码", 36: "真的替换应用", 37: "换标识后保留主题",
    38: "回答到一半时退出", 40: "换模型途中取消请求", 41: "登录时自动启动", 42: "菜单栏图标和菜单", 43: "加载失败的通知", 44: "模型库的估算和实际",
    45: "检查引擎更新",
    46: "splash 的流式回答和推理强度",
}


def say(*a):
    print(f"[{time.time() - T0:6.0f}s]", *a, flush=True)


def rec(item, verdict, text):
    results.append({"item": item, "verdict": verdict, "text": text})
    say(verdict, f"#{item} {NAMES[item]}：", text)


def check(item, ok, good, bad=None):
    rec(item, "PASS" if ok else "FAIL", good if ok else (bad or good))
    return ok


def want(*items):
    return not ONLY or bool(ONLY & set(items))


# ---- HTTP ----
_open = urllib.request.build_opener(urllib.request.ProxyHandler({})).open


def call(path, body=None, method=None, base=None, timeout=600, headers=None):
    """(status, headers, parsed JSON or text)"""
    data = None if body is None else json.dumps(body).encode()
    r = urllib.request.Request((base or B) + path, data, {"Content-Type": "application/json", **(headers or {})}, method=method)
    try:
        with _open(r, timeout=timeout) as x:
            s, h, raw = x.status, x.headers, x.read()
    except urllib.error.HTTPError as e:
        s, h, raw = e.code, e.headers, e.read()
    text = raw.decode("utf-8", "replace")
    try:
        return s, h, json.loads(text)
    except ValueError:
        return s, h, text


def get(path, base=None):
    s, _, d = call(path, base=base, timeout=30)
    if s != 200:
        raise RuntimeError(f"GET {path} -> {s} {str(d)[:200]}")
    return d


def wait(fn, secs, step=0.2):
    end = time.time() + secs
    while True:
        with contextlib.suppress(OSError, RuntimeError, http.client.HTTPException, KeyError):
            v = fn()
            if v:
                return v
        if time.time() > end:
            return None
        time.sleep(step)


class Events(threading.Thread):
    """Collects /lmm/events with the time each one arrived."""

    def __init__(self, base):
        super().__init__(daemon=True)
        self.base, self.seen, self.stop = base, [], False
        self.start()
        wait(lambda: self.seen, 5)

    def run(self):
        while not self.stop:
            try:
                with _open(self.base + "/lmm/events", timeout=60) as r:
                    for line in r:
                        if self.stop:
                            return
                        if line.startswith(b"data:"):
                            self.seen.append((time.time(), json.loads(line[5:])))
            except (OSError, ValueError, http.client.HTTPException):
                time.sleep(0.5)

    def find(self, code, since, model=None, secs=0):
        return wait(lambda: next(((t, e) for t, e in list(self.seen)
                                  if t >= since and e["code"] == code and (not model or e.get("model_id") == model)), None), secs, 0.05)


# ---- processes ----
def ps():
    out = subprocess.run(["ps", "-axww", "-o", "pid=,ppid=,command="], capture_output=True, text=True, errors="replace").stdout
    rows = []
    for l in out.splitlines():
        p = l.split(None, 2)
        if len(p) == 3:
            rows.append((int(p[0]), int(p[1]), p[2]))
    return rows


def engines_on(lo=18100, hi=18189):
    """Engine processes on the managers' own ports."""
    return [(pid, c) for pid, _, c in ps() if (m := re.search(r"--port (\d+)", c)) and lo <= int(m[1]) <= hi and "device_test" not in c]


def alive(p):
    return p.poll() is None


def jxa(code):
    r = subprocess.run(["osascript", "-l", "JavaScript", "-e", "ObjC.import('AppKit');" + code], capture_output=True, text=True, timeout=30)
    return r.returncode == 0, (r.stdout + r.stderr).strip()


def app_do(pid, what):
    """quit / hide / show, the way Cmd+Q, Cmd+H and a Dock click reach an app. No Accessibility permission needed."""
    if not MAC:
        return linux_do(pid, what)
    code = {"quit": "a.terminate", "hide": "a.hide", "show": "a.unhide; a.activateWithOptions(3)"}[what]
    ok, out = jxa(f"var a=$.NSRunningApplication.runningApplicationWithProcessIdentifier({pid}); if(a.isNil()) throw 'no such app'; String({code.split(';')[0]});"
                  + (code.split(";")[1] + ";" if ";" in code else "") + "'ok'")
    if not ok:
        raise RuntimeError(f"NSRunningApplication {what}: {out[:200]}")


def linux_do(pid, what):
    if what == "quit":
        os.kill(pid, signal.SIGTERM)
        return
    ids = subprocess.run(["xdotool", "search", "--pid", str(pid)], capture_output=True, text=True).stdout.split()
    for i in ids:
        subprocess.run(["xdotool", {"hide": "windowminimize", "show": "windowactivate"}[what], i], capture_output=True)


def binary(name):
    return REPO / "target" / A.profile / name


def start(cmd, log, **env):
    f = open(NOTES / log, "ab")
    e = {k: v for k, v in os.environ.items() if k.lower() not in ("http_proxy", "https_proxy", "all_proxy")}
    p = subprocess.Popen([str(c) for c in cmd], stdout=f, stderr=f, stdin=subprocess.DEVNULL, start_new_session=True, env={**e, **{k: str(v) for k, v in env.items()}})
    children.append(p)
    return p


def modeld(cfg=T, port=PORT, log="modeld.log"):
    p = start([binary("modeld")], log, LMM_CONFIG_DIR=cfg, XDG_CONFIG_HOME=XDG)
    base = f"http://127.0.0.1:{port}"
    if not wait(lambda: get("/lmm/status", base), 60):
        raise RuntimeError(f"modeld on {port} did not start, see {log}")
    return p


def stop(p, sig=signal.SIGINT, secs=40):
    t = time.time()
    if alive(p):
        p.send_signal(sig)
    try:
        p.wait(secs)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait(10)
    return time.time() - t


def set_port(port, cfg=T):
    f = cfg / "config.toml"
    text = f.read_text() if f.exists() else ""
    if re.search(r"(?m)^\s*gateway_port\s*=", text):
        text = re.sub(r"(?m)^\s*gateway_port\s*=.*$", f"gateway_port = {port}", text)
    else:
        text = f"gateway_port = {port}\n" + text
    f.write_text(text)


# ---- the manager's API ----
def models(base=None):
    return {m["id"]: m for m in get("/lmm/models", base)["models"]}


def mem_used():
    return get("/lmm/memory")["used_bytes"] or 0


def path_of(mid):
    return "/lmm/models/" + urllib.request.quote(mid, safe="")


def logs_of(mid):
    d = get(path_of(mid) + "/logs")
    if isinstance(d, dict):
        d = next((v for v in d.values() if isinstance(v, (list, str))), [])
    return d.splitlines() if isinstance(d, str) else [str(x) for x in d]


def ready(mid, secs=180, base=None):
    def state():
        i = models(base)[mid]["instance"]
        if i and i["state"] == "failed":
            raise SystemError(f"{mid} failed to load: {json.dumps(i)[-600:]}")
        return i if i and i["state"] == "ready" else None
    i = wait(state, secs, 0.3)
    if not i:
        raise RuntimeError(f"{mid} not ready after {secs}s")
    return i


def load(mid, params=None, base=None):
    s, _, d = call(path_of(mid) + "/load", {"params": params} if params else {}, base=base)
    if s != 200:
        raise RuntimeError(f"load {mid}: {s} {str(d)[:300]}")
    i = ready(mid, base=base)
    cache_line(mid, i, base)
    return i


def unload_all(base=None):
    for mid, m in models(base).items():
        if m["instance"] and m["instance"].get("managed"):
            call(path_of(mid) + "/unload", {"force": True}, base=base)
    wait(lambda: not any(m["instance"] and m["instance"].get("managed") for m in models(base).values()), 40)


cache_seen = []


def cache_line(mid, inst, base):
    """What llama-server says about its prompt cache, next to what its command line asks for."""
    if inst["engine"] != "llamacpp" or base:
        return
    lines = [l for l in logs_of(mid) if "prompt cache" in l.lower() or "cache-ram" in l.lower()]
    m = next((m for l in lines if (m := re.search(r"size limit:\s*(\d+|no limit)", l))), None)
    said = int(m[1]) if m and m[1].isdigit() else (0 if any("disabled" in l for l in lines) else None)
    asked = re.findall(r"--cache-ram (-?\d+)", inst["command_line"])
    cache_seen.append({"model": mid, "asked": int(asked[-1]) if asked else None, "engine_says": said, "lines": [l[-160:] for l in lines[:2]]})


def flags(inst):
    """The command line without the port, which differs on every start."""
    return re.sub(r"--port \d+", "", inst["command_line"])


def chat(mid, text="用一句话介绍你自己。", n=48, base=None, headers=None, **extra):
    return call("/v1/chat/completions", {"model": mid, "max_tokens": n, "messages": [{"role": "user", "content": text}], **extra}, base=base, headers=headers)


class Stream(threading.Thread):
    """A streamed answer in the background: when it started, ended, and how many pieces came."""

    def __init__(self, mid, text, n):
        super().__init__(daemon=True)
        self.body = {"model": mid, "max_tokens": n, "stream": True, "messages": [{"role": "user", "content": text}]}
        self.first = self.end = self.error = None
        self.pieces, self.conn = 0, None
        self.start()

    def run(self):
        try:
            self.conn = http.client.HTTPConnection("127.0.0.1", PORT, timeout=600)
            self.conn.request("POST", "/v1/chat/completions", json.dumps(self.body), {"Content-Type": "application/json"})
            r = self.conn.getresponse()
            if r.status != 200:
                self.error = f"{r.status} {r.read()[:200]}"
            for line in r:
                if line.startswith(b"data: {"):
                    self.first = self.first or time.time()
                    self.pieces += 1
        except Exception as e:  # closed by abort()
            self.error = self.error or repr(e)
        self.end = time.time()

    def abort(self):
        with contextlib.suppress(Exception):
            self.conn.sock.shutdown(socket.SHUT_RDWR)


# ---- preparation ----
def digest(folder):
    out = {}
    for p in sorted(folder.rglob("*")):
        if p.is_file() and p.name != "running.json" and (p.suffix in (".toml", ".key") or ".json" in p.name) and "runtime" not in p.relative_to(folder).parts[0]:
            out[str(p.relative_to(folder))] = hashlib.sha256(p.read_bytes()).hexdigest()
    return out


def webui_config(db):
    con = sqlite3.connect(f"file:{urllib.request.quote(str(db))}?mode=ro", uri=True, timeout=5)
    try:
        return hashlib.sha256(repr(con.execute("select * from config order by 1").fetchall()).encode()).hexdigest()
    finally:
        con.close()


def installed():
    """(pid, command line) of the installed app, or None."""
    return next(((pid, c) for pid, _, c in ps() if c.startswith(A.installed + "/Contents/MacOS/")), None)


def file_hash(f):
    return hashlib.sha256(f.read_bytes()).hexdigest() if f.exists() else None


def prepare():
    STATE["src"] = digest(SRC)
    oc = pathlib.Path(os.environ.get("XDG_CONFIG_HOME") or HOME / ".config") / "opencode"
    STATE["opencode"] = {p: hashlib.sha256(p.read_bytes()).hexdigest() for p in oc.glob("opencode.json*") if p.is_file()}
    STATE["login"] = file_hash(LOGIN)
    found = installed()
    STATE["running"] = bool(found)
    if found:
        pid, STATE["hidden"] = found[0], found[1].endswith(" --hidden")
        old = "http://127.0.0.1:11500"
        ms = models(old)
        STATE["ids"] = sorted(ms)
        STATE["loaded"] = [i for i, m in ms.items() if m["instance"] and m["instance"].get("managed")]
        busy = [i for i, m in ms.items() if m["instance"] and m["instance"].get("active")]
        STATE["version"] = get("/lmm/status", old)["version"]
        say("已装的 app 在运行，版本", STATE["version"], "，加载着", STATE["loaded"] or "无")
        if busy:
            sys.exit(f"停下：{busy} 正在回答请求，用户可能在用。什么都没改。")
        STATE["quit"] = True
        app_do(pid, "quit")
        if not wait(lambda: not installed(), 40):
            sys.exit("停下：已装的 app 40 秒内没有退出。")
        wait(lambda: not engines_on(), 20)
    # A second copy only brings the first one to the front and exits, so none may be left.
    if not A.no_app and (other := next((c for _, _, c in ps() if re.fullmatch(r"/.*/local-model-manager( --hidden)?", c)), None)):
        sys.exit(f"停下：另一个位置的管理器在运行，先退出它：{other}")
    left = engines_on()
    if left:
        sys.exit(f"停下：还有引擎进程在跑：{[c[:120] for _, c in left]}")
    for d in (T, T2, XDG):
        shutil.rmtree(d, ignore_errors=True)
        d.mkdir(mode=0o700)
    skip = {"running.json", "logs", "opencode-sync.json", "open-webui-sync.json", "cindy-sync.json"}
    for p in SRC.iterdir():
        # Bundled runtimes and drafts stay where they are; engines are found through the real path.
        if p.name in skip or p.is_symlink():
            continue
        if p.is_file():
            shutil.copy2(p, T / p.name)
        elif p.name == "engines":
            shutil.copytree(p, T / p.name)
    set_port(PORT)
    # splash refuses to start when less memory is free than its cap needs. A test needs no large cap.
    pf = T / "profiles.json"
    prof = json.loads(pf.read_text()) if pf.exists() else {}
    for mid, p in prof.items():
        l = p.get("load") if isinstance(p, dict) else None
        if isinstance(l, dict) and l.get("engine") == "splash" and str(l.get("max_memory", "")).rstrip("G").isdigit() and int(l["max_memory"][:-1]) > 14:
            l.update(max_memory="14G", expert_memory="7168M")
            notes.append(f"{mid}：副本里把专家内存降到 7168M、总上限降到 14G")
    if prof:
        pf.write_text(json.dumps(prof, ensure_ascii=False, indent=2))
    STATE["profiles"] = prof
    sync_copies(oc)


def sync_copies(oc):
    """OpenCode and Open WebUI sync, pointed at copies. If a redirect failed, the manager sees another
    path than the one it agreed on and refuses to write, so the real files are safe either way.
    Cindy isn't tested: its record stays behind and its database is set to a file that doesn't exist,
    so that the test's page can't find, read or change the real one."""
    sf = T / "settings.json"
    s = json.loads(sf.read_text()) if sf.exists() else {}
    s["cindy_db"] = str(T / "no-cindy.db")
    sf.write_text(json.dumps(s))
    f = SRC / "opencode-sync.json"
    if f.exists():
        link = json.loads(f.read_text())
        shutil.copytree(oc, XDG / "opencode", ignore=lambda d, names: [n for n in names if not n.startswith("opencode.json")])
        link["path"] = str(XDG / "opencode" / pathlib.Path(link["path"]).name)
        (T / f.name).write_text(json.dumps(link))
        STATE["oc_copy"] = link["path"]
    else:
        (XDG / "opencode").mkdir()
    try:
        webui_copy()
    except (OSError, sqlite3.Error, KeyError) as e:
        notes.append(f"Open WebUI 数据库没法复制，这部分同步没测：{e!r}")
        STATE["no_webui"] = True


def webui_copy():
    f = SRC / "open-webui-sync.json"
    if f.exists():
        link = json.loads(f.read_text())
        db = pathlib.Path(link["path"])
        copy = T / "webui-copy.db"
        a, b = sqlite3.connect(f"file:{urllib.request.quote(str(db))}?mode=ro", uri=True), sqlite3.connect(copy)
        a.backup(b)
        a.close(), b.close()
        os.chmod(copy, 0o600)
        STATE["webui"] = (db, webui_config(db))
        link["path"] = str(copy)
        (T / f.name).write_text(json.dumps(link))
        sf = T / "settings.json"
        s = json.loads(sf.read_text()) if sf.exists() else {}
        s["open_webui_db"] = str(copy)
        sf.write_text(json.dumps(s))


# ---- choice of models ----
class Pick:
    pass


def pick():
    p = Pick()
    p.all = {i: m for i, m in models().items() if not m["is_draft"] and m.get("path") and m["engines"]}
    p.pre = {}
    for i in p.all:
        s, _, d = call(path_of(i) + "/preview", {})
        p.pre[i] = d if s == 200 else {"error": d}
    fits = lambda i: p.pre[i].get("required_bytes", 1 << 60) <= p.pre[i].get("budget_bytes", 0)
    eng = lambda i: p.pre[i].get("engine")
    llama = sorted((i for i in p.all if eng(i) == "llamacpp" and fits(i) and not p.all[i].get("embedding")), key=lambda i: p.all[i]["size_bytes"])
    p.splash = next((i for i in p.all if eng(i) == "splash"), None)
    p.a = llama[0] if llama else None
    # A model whose cache isn't set to 0 by its own defaults shows whether a switch turns it off.
    p.b = next((i for i in llama[1:] if (p.pre[i].get("prompt_cache") or {}).get("source") != "set"), llama[-1] if len(llama) > 1 else p.splash)
    for i in p.all:
        d = p.pre[i]
        c = d.get("prompt_cache")
        notes.append(f"{i}：{eng(i)}，文件 {p.all[i]['size_bytes'] / GIB:.1f} GiB，需要 {d.get('required_bytes', 0) / GIB:.1f} / 预算 {d.get('budget_bytes', 0) / GIB:.1f} GiB，"
                     f"提示缓存 {c['bytes'] / GIB:.1f} GiB（{c['source']}，引擎默认 {c['engine_default_mib']} MiB）" if c else f"{i}：{eng(i)}，需要 {d.get('required_bytes', 0) / GIB:.1f} / 预算 {d.get('budget_bytes', 0) / GIB:.1f} GiB，没有提示缓存")
    say("选用：A =", p.a, "，B =", p.b, "，splash =", p.splash)
    return p


# ---- API tests ----
def t_upgrade(p):
    st = get("/lmm/status")
    ok = st["api_version"] == 2 and st["config_schema"] == {"newer": False, "version": 2}
    check(13, ok, f"api_version {st['api_version']}，config_schema {st['config_schema']}，ui {st['ui']}")
    bad = []
    if st["config_issues"]:
        bad.append(f"config_issues {st['config_issues']}")
    if not (T / "model-ids.json").exists():
        bad.append("没有生成 model-ids.json")
    if STATE.get("ids") and sorted(models()) != STATE["ids"]:
        bad.append(f"模型列表变了：旧 {STATE['ids']} 新 {sorted(models())}")
    now = json.loads((T / "profiles.json").read_text()) if (T / "profiles.json").exists() else {}
    if now != STATE["profiles"]:
        bad.append("profiles.json 内容变了")
    sf = SRC / "sharing.json"
    if sf.exists():
        sh = get("/lmm/sharing")
        STATE["sharing"] = sh
        if sh["errors"] or sh["unavailable_count"]:
            bad.append(f"共享：errors {sh['errors']}，失效 {sh['unavailable_count']} 个")
        if hashlib.sha256((T / "sharing.json").read_bytes()).hexdigest() != STATE["src"].get("sharing.json"):
            notes.append("sharing.json 在副本里被重写过（内容见 9 的结果）")
    sync = []
    for client, key in (("opencode", "opencode-sync.json"), ("open-webui", "open-webui-sync.json")):
        if not (SRC / key).exists() or client == "open-webui" and STATE.get("no_webui"):
            sync.append(f"{client} 没开同步")
            continue
        d = wait(lambda: (x := get(f"/lmm/clients/{client}")) and x["state"] == "current" and x, 15) or get(f"/lmm/clients/{client}")
        sync.append(f"{client} {d['state']}/auto_sync {d['auto_sync']}")
        if client == "open-webui" and d["state"] != "current":
            webui_facts()
        if d["state"] != "current" or not d["auto_sync"]:
            bad.append(f"{client} 同步状态 {d['state']} {d.get('reason') or ''}")
    if STATE.get("oc_copy") and f":{PORT}/" not in pathlib.Path(STATE["oc_copy"]).read_text():
        bad.append("OpenCode 副本里的地址没有更新成测试端口")
    if p.splash and STATE.get("webui") and "open-webui current/auto_sync True" in sync:
        n = versions()
        load(p.splash)
        time.sleep(2)
        unload_all()
        time.sleep(2)
        if versions() != n:
            bad.append(f"加载卸载一次 {p.splash}，Open WebUI 里多了 {versions() - n} 个模型版本")
        else:
            sync.append("加载卸载不会给 Open WebUI 加模型版本")
    check(9, not bad, f"参数、共享（{len((STATE.get('sharing') or {}).get('models', []))} 个模型）都在；" + "，".join(sync), "；".join(bad))


def versions():
    con = sqlite3.connect(T / "webui-copy.db")
    try:
        return con.execute("select count(*) from model_history").fetchone()[0]
    finally:
        con.close()


def webui_facts():
    """Why the copy didn't sync. No keys, chats or names of people."""
    s, _, r = call("/lmm/clients/open-webui", {"auto_sync": True}, "PUT")
    notes.append(f"Open WebUI 再应用一次：{s} " + str({k: v for k, v in r.items() if k != "path"} if isinstance(r, dict) else r)[:400])
    con = sqlite3.connect(T / "webui-copy.db")
    try:
        conf = dict(con.execute("select key, value from config where key like 'chat.context_compaction%' or key in ('openai.api_base_urls', 'openai.enable')"))
        keys = json.loads((con.execute("select value from config where key='openai.api_keys'").fetchone() or ["[]"])[0])
        params = lambda p: json.loads(p or "{}")
        rows = [(i, bool(o), b, a, params(p).get("compact_token_threshold"), sorted(params(p).get("model_controls") or {}))
                for i, o, b, a, p in con.execute("select id, user_id, base_model_id, is_active, params from model")]
        columns = [c[1] + ("!" if c[3] else "") for c in con.execute("pragma table_info(model)")]
        people = con.execute("select sum(role = 'admin'), count(*) from user").fetchone()
        notes.append(f"Open WebUI：{conf}；密钥 {['空' if not k else '默认' if k == 'local' else '有' for k in keys]}；管理员/用户 {people}；model 列 {columns}")
        notes.append(f"Open WebUI 模型行（id，有主人，base，启用，压缩阈值，菜单）：{rows}")
    except (sqlite3.Error, ValueError, AttributeError) as e:
        notes.append(f"Open WebUI 数据库读不出：{e!r}")
    finally:
        con.close()
    link = json.loads((T / "open-webui-sync.json").read_text())
    notes.append(f"同步记录：阈值 {link.get('thresholds')}，菜单 {sorted(link.get('reasoning') or {})}；compaction.json "
                 + ((T / "compaction.json").read_text()[:300] if (T / "compaction.json").exists() else "没有"))
    log = {l.split("lmm_core")[-1].strip()[-300:] for l in (NOTES / "modeld.log").read_text(errors="replace").splitlines() if "sync" in l.lower()}
    notes.append(f"日志里关于同步的：{sorted(log)[:6]}")


def t_cache(p):
    real = {}
    for e in get("/lmm/status")["engines"]:
        if e["id"] == "llamacpp" and e["path"]:
            r = subprocess.run([e["path"], "--help"], capture_output=True, text=True, errors="replace", timeout=60)
            m = re.search(r"--cache-ram N.*?default:\s*(-?\d+)", r.stdout + r.stderr, re.S)
            real["help"] = int(m[1]) if m else None
            real["version"] = e["version"]
    STATE["llama_version"] = real.get("version")
    listed = {i: d["prompt_cache"] for i, d in p.pre.items() if d.get("engine") == "llamacpp" and d.get("prompt_cache")}
    if not listed:
        return rec(14, "SKIP", "没有 llama.cpp 模型")
    defaults = {c["engine_default_mib"] for c in listed.values()}
    check(14, defaults == {real["help"]}, f"预览里的引擎默认值 {defaults} 和 --help 的 {real['help']} 一致（{real['version']}）；各模型：" +
          "，".join(f"{i} {c['limit_mib']} MiB/{c['source']}" for i, c in listed.items()), f"预览 {defaults}，--help {real['help']}")
    # Set on purpose, and left to the manager, to see that the number reaches the engine.
    # llama-server only logs it at the trace level.
    extra = [*(((STATE["profiles"].get(p.a) or {}).get("load") or {}).get("extra_args") or []), "-lv", "4"]
    for cram in (1024, None):
        unload_all()
        load(p.a, {"cache_ram": cram, "ctx_size": 8192, "extra_args": extra})
    unload_all()


def t_cache_log():
    told = [c for c in cache_seen if c["engine_says"] is not None]
    bad = [c for c in told if c["engine_says"] != (8192 if c["asked"] is None else c["asked"])]
    if cache_seen and not told:
        rec(14, "SKIP", "引擎日志里没有提示缓存的上限：" + json.dumps(cache_seen[:2], ensure_ascii=False))
    if told:
        check(14, not bad, f"{len(told)} 次加载打开了详细日志，引擎日志里的提示缓存上限都和启动命令一致：" + str(sorted({(c['asked'], c['engine_says']) for c in told}, key=str)),
              "引擎日志对不上：" + json.dumps(bad[:3], ensure_ascii=False))


def t_switch(p):
    if not (p.a and p.b):
        return rec(16, "SKIP", "放得下的模型不足两个")
    # Without a value of its own, the manager sizes the cache by what is free. That is what
    # memory a stopped engine hasn't given back yet would spoil. A launch script or extra
    # arguments may still fix the value, so prefer the model where the manager decides.
    first, target, own = p.a, p.b, None
    for t, other in ((p.b, p.a), (p.a, p.b)):
        if p.pre[t].get("prompt_cache"):
            _, _, d = call(path_of(t) + "/preview", {"params": {"cache_ram": None}})
            if ((d.get("prompt_cache") or {}).get("source") if isinstance(d, dict) else None) in ("auto", "engine"):
                first, target, own = other, t, {"cache_ram": None}
                break
    unload_all()
    time.sleep(3)
    fresh = flags(load(target, own))
    unload_all()
    time.sleep(3)
    load(first)
    t = time.time()
    direct = flags(load(target, own))
    took = time.time() - t
    call(path_of(target) + "/unload", {})
    load(first)
    call(path_of(first) + "/unload", {})
    after = flags(load(target, own))
    same = fresh == direct == after
    diff = "" if same else "\n".join(["空载: " + fresh, "直接切: " + direct, "卸载后马上加载: " + after])
    cr = re.findall(r"--cache-ram \S+", fresh)
    check(16, same, f"{first} → {target}：空载加载、直接切换（{took:.0f} 秒）、卸载后马上加载，启动命令三次一样（{cr[-1] if cr else '没有 --cache-ram，用引擎默认'}）", "启动命令不一样：\n" + diff)
    unload_all()


def t_autoload_keepalive(p, ev):
    unload_all()
    time.sleep(3)
    before = mem_used()
    t = time.time()
    s, _, d = call("/api/generate", {"model": p.a, "prompt": "只回答一个字：好", "stream": False, "keep_alive": 0, "options": {"num_predict": 16}})
    done = time.time()
    e = ev.find("model_loading", t, p.a)
    check(2, bool(e) and e[0] - t < 1 and e[1].get("reason") == "request", f"请求没加载的模型，{(e[0] - t) * 1000:.0f} 毫秒后就推送“加载中”" if e else "没有收到 model_loading 事件")
    u = ev.find("model_unloaded", t, p.a, 30)
    peak = mem_used()
    freed = wait(lambda: mem_used() - before < 1.5 * GIB, 15)
    left = engines_on()
    ok = s == 200 and u and u[1].get("reason") == "keep_alive" and freed and not left
    check(20, bool(ok), f"keep_alive 0：回答 {s}，答完 {u[0] - done:.1f} 秒后卸载，已用内存回到加载前（差 {(mem_used() - before) / GIB:+.1f} GiB），没有残留进程" if u else "",
          f"状态 {s}，卸载事件 {u and u[1].get('reason')}，内存差 {(mem_used() - before) / GIB:+.1f} GiB（刚卸载时 {(peak - before) / GIB:+.1f}），残留 {len(left)}，{str(d)[:200]}")


def t_residency(p, ev):
    if not (p.a and p.b):
        return rec(21, "SKIP", "放得下的模型不足两个")
    old = get("/lmm/status")["residency"]["idle_unload_minutes"]
    unload_all()
    call("/lmm/settings", {"residency": {"idle_unload_minutes": 1}}, "PUT")
    try:
        chat(p.a, n=8)
        time.sleep(1)
        r = models()[p.a]["residency"]
        left = (r["unload_at"] or 0) - time.time()
        limit = r["idle_limit"] or {}
        a = check(21, limit.get("secs") == 60 and limit.get("source") == "default" and 40 < left <= 61, f"客户端触发加载后有倒计时（剩 {left:.0f} 秒，来源 {limit.get('source')}）", f"residency {r}")
        call(path_of(p.a) + "/pin", {"pinned": True}, "PUT")
        m = models()[p.a]
        s, h, d = chat(p.b, n=8)
        kept = models()[p.a]["instance"] is not None
        code = (d.get("error") or {}).get("type") if isinstance(d, dict) else None
        check(21, m["pinned"] and m["residency"]["unload_at"] is None and s == 409 and kept, f"钉住后倒计时消失，请求别的模型返回 409（{code}，x-should-retry {h.get('x-should-retry')}），原模型还在",
              f"pinned {m['pinned']}，unload_at {m['residency']['unload_at']}，状态 {s} {str(d)[:200]}，原模型在：{kept}")
        call(path_of(p.a) + "/pin", {"pinned": False}, "PUT")
        t = time.time()
        u = ev.find("model_unloaded", t, p.a, 75)
        check(21, bool(u) and u[1].get("reason") == "idle", f"取消钉住后 {u[0] - t:.0f} 秒因闲置自动卸载" if u else "取消钉住后 75 秒没有自动卸载")
    finally:
        call(path_of(p.a) + "/pin", {"pinned": False}, "PUT")
        call("/lmm/settings", {"residency": {"idle_unload_minutes": old}}, "PUT")


def t_give_up(p):
    """The client of a switch goes away while the old engine is still ending."""
    if not (p.a and p.b):
        return rec(40, "SKIP", "放得下的模型不足两个")
    unload_all()
    load(p.a)
    state = lambda: (models()[p.a]["instance"] or {}).get("state")
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=30)
    c.request("POST", "/v1/chat/completions", json.dumps({"model": p.b, "max_tokens": 4, "messages": [{"role": "user", "content": "1"}]}),
              {"Content-Type": "application/json"})
    caught = wait(lambda: state() != "ready", 20, 0.005) and state() == "stopping"
    c.sock.shutdown(socket.SHUT_RDWR)
    c.close()
    gone = wait(lambda: state() != "stopping", 20)
    s, _, d = chat(p.a, n=4)
    check(40, gone and s == 200, "取消后旧模型正常卸载，再请求它能重新加载" + ("" if caught else "（引擎退得太快，没卡在要测的那一刻）"), f"旧模型停在 {state()}，再请求它返回 {s} {str(d)[:200]}")


def t_wait(p):
    if not (p.a and p.b):
        return rec(22, "SKIP", "放得下的模型不足两个")
    unload_all()
    load(p.a)
    chat(p.a, n=4)
    st = Stream(p.a, "从 1 开始一直往后数，用逗号隔开，不要停。", 200)
    wait(lambda: st.first, 60, 0.05)
    t = time.time()
    s, _, d = chat(p.b, n=8)
    st.join(5)
    check(22, s == 200 and st.end and not st.error and st.pieces > 5, f"前一个回答（{st.end - st.first:.1f} 秒）完整结束后才切换，后一个请求 {time.time() - t:.0f} 秒后得到回答" if st.end else "",
          f"后一个请求 {s} {str(d)[:200]}；前一个：{st.pieces} 段，{st.error}")
    st = Stream(p.b, "从 1 开始一直往后数到 3000，用逗号隔开，不要省略，不要停。", 6000)
    wait(lambda: st.first, 60, 0.05)
    t = time.time()
    s, h, d = chat(p.a, n=8)
    took = time.time() - t
    running = st.end is None
    st.abort()
    kind = (d.get("error") or {}).get("type") if isinstance(d, dict) else None
    if s == 200:
        rec(22, "SKIP", f"长回答不到 10 秒就结束了（{st.pieces} 段），没测到超时")
    else:
        check(22, s == 409 and kind == "model_busy" and 9 <= took <= 13 and running, f"回答超过 10 秒：等了 {took:.1f} 秒后返回 409 model_busy（Retry-After {h.get('Retry-After')}），前一个没被打断", f"{s} {kind} {took:.1f} 秒，前一个还在：{running}")
    time.sleep(1)
    unload_all()


def t_embed(p):
    unload_all()
    prof = (STATE["profiles"].get(p.a) or {}).get("load") or {}
    load(p.a, {"extra_args": [*(prof.get("extra_args") or []), "--embeddings", "--pooling", "mean"], "ctx_size": 4096})
    s, _, d = call("/api/embed", {"model": p.a, "input": ["你好", "hello world"]})
    v = d.get("embeddings") if isinstance(d, dict) else None
    ok = s == 200 and v and len(v) == 2 and len(v[0]) > 100 or (not MAC and s == 200)
    check(23, bool(ok), f"/api/embed 返回 {len(v or [])} 个向量，每个 {len(v[0]) if v else 0} 维", f"{s} {str(d)[:300]}")
    unload_all()


EMBEDDING = "https://huggingface.co/nomic-ai/nomic-embed-text-v1.5-GGUF/resolve/main/nomic-embed-text-v1.5.Q4_K_M.gguf"


def small_embeddings():
    return [m for m in models().values() if m.get("embedding") and m["size_bytes"] < 1.5 * GIB]


def fetch_embedding():
    """Into the copy's own folder, which goes away with it. Checked against the hash the site names."""
    folder = T / "embedding"
    folder.mkdir()
    f = folder / EMBEDDING.rsplit("/", 1)[1]
    head = subprocess.run(["curl", "-sfI", "-m", "30", EMBEDDING], capture_output=True, text=True).stdout
    want_hash = re.search(r'(?im)^x-linked-etag:\s*"?([0-9a-f]{64})', head)
    if not want_hash or subprocess.run(["curl", "-sfL", "-m", "600", "-o", f, EMBEDDING]).returncode:
        raise RuntimeError("下载不了嵌入模型")
    if hashlib.sha256(f.read_bytes()).hexdigest() != want_hash[1]:
        f.unlink()
        raise RuntimeError("嵌入模型的校验和不对，已删掉")
    s, _, d = call("/lmm/model-dirs", {"action": "add", "path": str(folder)})
    if s != 200:
        raise RuntimeError(f"加不了模型目录：{s} {str(d)[:200]}")
    wait(small_embeddings, 20)


def t_beside(p):
    small = small_embeddings()
    if not small and A.fetch_embedding:
        try:
            fetch_embedding()
        except RuntimeError as e:
            return rec(32, "SKIP", str(e))
        small = small_embeddings()
    if not small:
        return rec(32, "SKIP", "这台电脑上没有小于 1.5 GiB 的嵌入模型（GGUF）")
    e = min(small, key=lambda m: m["size_bytes"])["id"]
    unload_all()
    ctx = lambda: re.search(r" -c (\d+)", call(path_of(p.a) + "/preview", {})[2]["command_line"])
    alone = ctx()
    s1, _, d = chat(p.a, n=8)
    s2, _, v = call("/api/embed", {"model": e, "input": ["The weather is lovely today", "It is sunny and warm outside", "The database connection failed"]})
    if s1 != 200 or s2 != 200:
        return check(32, False, "", f"聊天 {s1} {str(d)[:200]}；嵌入 {s2} {str(v)[:200]}")
    dot = lambda a, b: sum(x * y for x, y in zip(a, b)) / (sum(x * x for x in a) * sum(y * y for y in b)) ** 0.5
    near, far = dot(v["embeddings"][0], v["embeddings"][1]), dot(v["embeddings"][0], v["embeddings"][2])
    up = lambda: {mid: m["instance"] for mid, m in models().items() if m.get("instance") and m["instance"].get("managed")}
    before = up()
    for _ in range(3):
        chat(p.a, n=8)
        call("/api/embed", {"model": e, "input": "再查一次"})
    now = up()
    same = set(before) == set(now) == {p.a, e} and all(before[m]["started_at"] == now[m]["started_at"] for m in now)
    held = (get(path_of(e) + "/monitor").get("process") or {}).get("memory_bytes") or 0
    est = now.get(e, {}).get("est_memory_bytes") or 0
    note = f"{e} 实测 {held / GIB:.2f} GiB，估算 {est / GIB:.2f} GiB；意思相近的两句 {near:.2f}，不相关的 {far:.2f}"
    check(32, same and (near > far or not MAC), f"轮流用了三次都没换模型。{note}", f"加载着的：{sorted(now)}。{note}")
    if p.splash:
        slot = call(path_of(p.splash) + "/preview", {})[2].get("embedding_slot")
        notes.append(f"{p.splash} 的预览怎么说嵌入模型：{json.dumps(slot, ensure_ascii=False)}")
    beside = ctx()
    check(32, (alone and alone[1]) == (beside and beside[1]), "嵌入模型留着时，聊天模型预览的上下文和单独加载时一样", f"-c {alone and alone[1]} → {beside and beside[1]}")
    unload_all()


def t_speed(p):
    def one(mid, path, body):
        s, _, d = call(path, {"model": mid, **body})
        time.sleep(1)
        return s, get(path_of(mid) + "/monitor?recent=1")["last"], d
    q = "写一段大约一百字的话，介绍一下海边的早晨。"
    msgs = [{"role": "user", "content": q}]
    load(p.a)
    bad, good = [], []
    for path, body in (("/v1/messages", {"max_tokens": 200, "messages": msgs}), ("/v1/responses", {"max_output_tokens": 200, "input": q})):
        s, last, d = one(p.a, path, body)
        line = [l for l in logs_of(p.a) if "eval time =" in l and "prompt eval" not in l]
        m = re.search(r"([\d.]+) tokens per second", line[-1]) if line else None
        said, shown = float(m[1]) if m else None, last and last["gen_tps"]
        (good if s == 200 and said and shown and abs(said - shown) < 0.02 * said else bad).append(f"{path} 监控 {shown}，引擎日志 {said}" + ("" if s == 200 else f"，{s} {str(d)[:150]}"))
        if not said:
            bad.append("引擎日志最后几行：" + " / ".join(l[-140:] for l in logs_of(p.a)[-4:]))
    check(24, not bad, "llama.cpp 不流式：" + "；".join(good), "；".join(bad + good))
    pr = get(path_of(p.a) + "/monitor")["process"]
    STATE["mem"] = {p.a: pr["memory_bytes"]}
    if p.splash:
        try:
            unload_all()
            load(p.splash)
            s, last, d = one(p.splash, "/v1/messages", {"max_tokens": 200, "messages": msgs})
            s2, last2, _ = one(p.splash, "/v1/chat/completions", {"max_tokens": 200, "messages": msgs})
            rec(24, "PASS" if s == s2 == 200 else "FAIL", f"splash 不流式：/v1/messages {s}，速度 {last and last['gen_tps']}，输出 {last and last['completion_tokens']} token；/v1/chat/completions {s2}，速度 {last2 and last2['gen_tps']}（null 表示引擎没报）")
            STATE["mem"][p.splash] = get(path_of(p.splash) + "/monitor")["process"]["memory_bytes"]
        except (RuntimeError, SystemError) as e:
            rec(24, "FAIL", f"splash：{e}")


def t_splash(p):
    """What only the real splash can show: our own request for token counts stays out of the client's stream, and the
    Responses API takes the efforts that clients send."""
    if not p.splash:
        why = "；".join(f"{i} 用 {d.get('engine') or '没有引擎'}" for i, d in p.pre.items())
        return rec(46, "SKIP", f"没有一个（草稿以外的）模型会用 splash 加载：{why}")
    unload_all()
    try:
        load(p.splash)
    except (RuntimeError, SystemError) as e:
        return rec(46, "FAIL", f"{p.splash} 加载失败：{e}")
    engine = (models()[p.splash]["instance"] or {}).get("engine")
    if engine != "splash":
        return rec(46, "SKIP", f"{p.splash} 实际由 {engine} 加载，不是 splash")

    def stream(**extra):
        body = {"model": p.splash, "max_tokens": 48, "temperature": 0, "stream": True, "messages": [{"role": "user", "content": "用一句话介绍海边的早晨。"}], **extra}
        conn = http.client.HTTPConnection("127.0.0.1", PORT, timeout=600)
        conn.request("POST", "/v1/chat/completions", json.dumps(body), {"Content-Type": "application/json"})
        r = conn.getresponse()
        if r.status != 200:
            raise RuntimeError(f"流式对话 {r.status} {r.read()[:200]}")
        chunks = [json.loads(line[6:]) for line in r if line.startswith(b"data: {")]
        time.sleep(1)
        return chunks, get(path_of(p.splash) + "/monitor?recent=1")["last"] or {}

    bad = []
    try:
        plain, seen = stream()
        asked, _ = stream(stream_options={"include_usage": True})
    except RuntimeError as e:
        return rec(46, "FAIL", str(e))
    empty = [c for c in plain if not c.get("choices")]
    usage = next((c["usage"] for c in asked if c.get("usage")), None)
    if not plain or empty:
        bad.append(f"客户端没要用量，却收到 {len(empty)} 个 choices 为空的数据块：{str(empty[:1])[:200]}")
    if not usage:
        bad.append("客户端要了用量，却没收到")
    elif seen.get("prompt_tokens") != usage["prompt_tokens"] or not seen.get("completion_tokens"):
        # The same question: the prompt's count is exact only if the engine said it.
        bad.append(f"监控记下输入 {seen.get('prompt_tokens')}、输出 {seen.get('completion_tokens')} token，引擎自己报的是 {usage}")
    for effort in ("medium", "none"):
        s, _, d = call("/v1/responses", {"model": p.splash, "max_output_tokens": 48, "input": "说一个字。", "reasoning": {"effort": effort}})
        if s != 200:
            bad.append(f"/v1/responses 的 effort {effort} 返回 {s}：{str(d)[:200]}")
    check(46, not bad, f"{p.splash}：流式回答 {len(plain)} 个数据块，没有多出来的空块，输入 {seen.get('prompt_tokens')}、输出 {seen.get('completion_tokens')} token 和引擎一致；effort medium 和 none 都有回答", "；".join(bad))


def t_lan():
    sh = STATE.get("sharing") or {}
    key = T / "sharing.key"
    if not (sh.get("enabled") and sh.get("addresses") and sh.get("models") and key.exists()):
        return rec(12, "SKIP", "家庭共享没开")
    ms = models()
    # Claude Code always sends an effort level; a shared model without levels answers 400 by design.
    levels = [i for i in sh["models"] if (sh["capabilities"].get(i) or {}).get("efforts") and i in ms]
    if not levels:
        return rec(12, "SKIP", "共享的模型都没有推理档位，Claude Code 的请求按规则返回 400")
    mid = next((i for i in levels if ms[i]["instance"]), next((i for i in levels if "llamacpp" in ms[i]["engines"]), levels[0]))
    base, k = sh["addresses"][0], key.read_text().strip()
    out, ok = [], True
    for name in ("claude-code-messages", "claude-code-count-tokens"):
        r = json.loads((REPO / f"crates/modeld/tests/replay/{name}.json").read_text())["request"]
        body = {**r["body"], "model": mid}
        if "max_tokens" in body:
            body["max_tokens"] = 1024
        s, h, d = call(r["path"], body, base=base, headers={**{a: b.replace("{key}", k) for a, b in r["headers"].items()}})
        fine = s == 200 and (name.endswith("tokens") or "message_stop" in str(d))
        ok &= fine
        out.append(f"{name} {s}" + ("" if fine else " " + str(d)[:200].replace(k, "***")))
    s, _, _ = call("/v1/messages", {"model": mid}, base=base, headers={"x-api-key": "wrong"})
    check(12, ok and s == 401, f"从局域网地址重放 Claude Code 的真实请求（带 context_management，模型 {mid}）：" + "，".join(out) + f"；错误密钥 {s}")


@contextlib.contextmanager
def shared(p, **switches):
    """Sharing in the copy of the settings, put back as it was afterwards."""
    old = get("/lmm/sharing")
    s, _, d = call("/lmm/sharing", {"enabled": True, "models": old["models"] or [p.a], **switches}, "PUT")
    if s != 200:
        raise RuntimeError(f"开不了家庭共享：{s} {str(d)[:200]}")
    try:
        yield get("/lmm/sharing")
    finally:
        back = {"enabled": old["enabled"], "tailscale": old["tailscale"], "ipv6": old["ipv6"]}
        call("/lmm/sharing", {**back, "models": old["models"]} if old["models"] else {**back, "enabled": False}, "PUT")


def reach(url, key=None):
    """The status of a shared address, or 0 when nothing answers there."""
    try:
        return call("/v1/models", base=url, timeout=5, headers={"Authorization": f"Bearer {key}"} if key else None)[0]
    except OSError:
        return 0


def cut_off(url):
    """Whether this computer can't connect to its own address at all, whatever listens there.
    Tailscale on macOS is known for it with its IPv6 address, while other devices get through."""
    ip = urllib.parse.urlsplit(url).hostname
    try:
        with socket.create_server((ip, 0), family=socket.AF_INET6 if ":" in ip else socket.AF_INET) as s:
            socket.create_connection((ip, s.getsockname()[1]), 5).close()
        return False
    except (socket.timeout, TimeoutError):  # two classes before Python 3.10
        return True
    except OSError:
        return False


def t_networks(p):
    old = get("/lmm/sharing")
    if old["tailscale"] or old["ipv6"]:
        return rec(33, "SKIP", "开关本来就开着，不动它")
    with shared(p, tailscale=True, ipv6=True) as sh:
        key = call("/lmm/sharing/key/reveal", {})[2]["key"]
        by = {n: [x["url"] for x in sh["listening"] if x["network"] == n] for n in ("lan", "tailscale", "ipv6")}
        for net, code, name in (("tailscale", "no_tailscale", "Tailscale"), ("ipv6", "no_ipv6", "IPv6 局域网")):
            if not by[net]:
                rec(33, "SKIP" if code in sh["errors"] else "FAIL", f"没找到 {name} 地址，提示 {code if code in sh['errors'] else sh['errors']}")
                continue
            # From this computer to its own address: the source is an address of the same network.
            got = {u: (reach(u, key), reach(u)) for u in by[net]}
            for u in [u for u, g in got.items() if g == (0, 0) and cut_off(u)]:
                del got[u]
                kind = "IPv6" if "[" in u else "IPv4"
                rec(33, "SKIP", f"{name} 的 {kind} 地址从本机连不上，换成一个空的测试服务也一样，和管理器无关，要用另一台设备测")
            if not got:
                continue
            call("/lmm/sharing", {"enabled": True, net: False}, "PUT")
            closed = wait(lambda: all(reach(u, key) == 0 for u in got), 10)
            check(33, all(g == (200, 401) for g in got.values()) and closed and all(reach(u, key) == 200 for u in by["lan"]),
                  f"{name}：{len(got)} 个地址带密钥能用、不带密钥 401，关掉开关后连不上，局域网不受影响", f"{name}：{list(got.values())}，关掉后{'连不上' if closed else '还能连'}")


def t_pair(p):
    with shared(p) as sh:
        url = next((x["url"] for x in sh["listening"] if x["network"] == "lan"), None)
        if not url:
            return rec(34, "SKIP", "没有局域网地址")
        start = lambda name: call("/lmm/sharing/pairing", {"name": name, "models": [sh["models"][0]]})[2]
        redeem = lambda code: call("/pair", {"code": code}, base=url)
        name = f"device-test-{os.getpid()}"
        a = start(name)
        wrong = "00000000" if a["code"] != "00000000" else "11111111"
        s1 = redeem(wrong)[0]
        s2, _, d = redeem(a["code"])
        s3 = redeem(a["code"])[0]
        listed = [m["id"] for m in call("/v1/models", base=url, headers={"x-api-key": d.get("key", "")})[2].get("data", [])] if s2 == 200 else []
        device = next((x["id"] for x in get("/lmm/sharing")["devices"] if x["name"] == name), None)
        if device:
            call(f"/lmm/sharing/devices/{device}", {}, "DELETE")
        gone = s2 == 200 and reach(url, d["key"]) == 401
        check(34, (s1, s2, s3) == (403, 200, 403) and listed == [sh["models"][0]] and gone,
              "输错被拒，正确的配对码换到密钥，只看得到选中的模型，用过的码作废，撤销设备后密钥失效", f"{s1} {s2} {s3}，看到 {listed}，撤销后失效 {gone}")
        b = start(name)
        tries = [redeem(wrong if wrong != b["code"] else "22222222")[0] for _ in range(5)]
        late = redeem(b["code"])[0]
        check(34, tries == [403] * 5 and late == 403, "输错 5 次后，正确的码也不能用了", f"{tries} {late}")
        call("/lmm/sharing/pairing", {}, "DELETE")


def t_rename(p):
    """On a copy (an APFS clone) in a folder of its own, so the real file keeps its name."""
    d = T2 / "models"
    d.mkdir()
    src = pathlib.Path(p.all[p.a]["path"])
    a, b = d / "rename-before-Q4_K_M.gguf", d / "rename-after-Q4_K_M.gguf"
    subprocess.run(["cp", "-c", src, a] if MAC else ["cp", src, a], check=True)
    keep = [l for l in (T / "config.toml").read_text().splitlines()]
    paths, on = [], False
    for l in keep:
        if l.strip().startswith("["):
            on = l.strip() == "[engine_paths]"
        elif on and "=" in l:
            paths.append(l)
    sp = (json.loads((T / "settings.json").read_text()) if (T / "settings.json").exists() else {}).get("engine_paths")
    (T2 / "config.toml").write_text(f"gateway_port = {PORT2}\nmodel_dirs = [{json.dumps(str(d))}]\nprobe_ports = []\n[engine_paths]\n" + "\n".join(paths) + "\n")
    (T2 / "settings.json").write_text(json.dumps({"engine_paths": sp or {}}))
    unload_all()
    base = f"http://127.0.0.1:{PORT2}"
    q = modeld(T2, PORT2, "modeld-rename.log")
    try:
        old = next(i for i, m in models(base).items() if m["path"] and "rename-before" in m["path"])
        s1, _, d1 = chat(old, n=8, base=base)
        call(path_of(old) + "/unload", {}, base=base)
        a.rename(b)
        call("/lmm/rescan", {}, base=base)
        m = next(m for m in models(base).values() if m["path"] and "rename-after" in m["path"])
        s2, _, d2 = chat(old, n=8, base=base)
        listed = [x["id"] for x in get("/v1/models", base)["data"]]
        check(10, s1 == s2 == 200 and m["id"] != old and old in m["aliases"] and m["id"] in listed and old not in listed,
              f"改名后新 ID {m['id']}，旧 ID {old} 仍能对话（{s2}），模型列表只列新 ID", f"{s1} {s2} {str(d2)[:200]}，新 {m['id']}，别名 {m['aliases']}")
        unload_all(base)
    finally:
        stop(q)


def t_library(p):
    """The page's numbers next to the files and to what a loaded model really takes. One look must not start anything."""
    unload_all()
    t = time.time()
    lib = get("/lmm/library")
    took = time.time() - t
    ms, rows = models(), {m["id"]: m for m in lib["models"]}
    bad = [] if not engines_on() else ["打开模型库启动了引擎"]
    if missing := [i for i in p.all if i not in rows]:
        bad.append(f"模型库里没有 {missing}")
    bad += [f"{i} 大小不同：模型库 {r['size_bytes']}，模型列表 {ms[i]['size_bytes']}" for i, r in rows.items() if i in ms and r["size_bytes"] != ms[i]["size_bytes"]]
    if not max((r["size_bytes"] for r in rows.values()), default=0) <= lib["total_bytes"] <= sum(r["size_bytes"] for r in rows.values()):
        bad.append(f"总大小 {lib['total_bytes']} 对不上")
    check(44, not bad, f"{len(rows)} 个模型一共 {lib['total_bytes'] / GIB:.1f} GiB，大小和模型列表一致，读取用了 {took * 1000:.0f} 毫秒，没有启动引擎", "；".join(bad))
    notes.append("模型库的判断：" + "，".join(f"{i} {r['fit']['code']}" for i, r in rows.items() if r["fit"]))
    for mid in dict.fromkeys(i for i in (p.a, p.splash) if i in rows):
        fit = rows[mid]["fit"]
        t = time.time() * 1000
        try:
            load(mid)
        except (RuntimeError, SystemError) as e:
            check(44, fit["level"] != "fits", f"{mid} 没有加载成功，模型库也没有说它装得下（{fit['code']}）", f"模型库说 {mid} 装得下，加载却失败：{e}"[:600])
            continue
        s, _, d = chat(mid, n=16)
        time.sleep(1)
        held = (get(path_of(mid) + "/monitor").get("process") or {}).get("memory_bytes") or 0
        used = next(m for m in get("/lmm/library")["models"] if m["id"] == mid)["last_used_ms"] or 0
        need = fit["needed_bytes"]
        # The estimate counts on a full context and prompt cache, so it may be well above, but not below.
        ok = s == 200 and used >= t - 1000 and (not MAC or need is None or held < need * 1.1)
        check(44, ok, f"{mid}：估算 {(need or 0) / GIB:.1f} GiB（{fit['code']}，上限 {(fit['limit_bytes'] or 0) / GIB:.1f}），刚加载好实测 {held / GIB:.1f} GiB，“上次使用”随请求更新",
              f"{mid}：估算 {need and need / GIB}，实测 {held / GIB:.1f} GiB，回答 {s}，上次使用 {used}（请求在 {t:.0f}）")
        unload_all()


def t_engine_updates(p):
    """Asks GitHub once, as the button does. Downloads nothing."""
    engines = {e["id"]: e for e in get("/lmm/status")["engines"]}
    s, _, d = call("/lmm/engines/check-updates", {}, timeout=60)
    if s != 200 or not d["engines"]:
        return rec(45, "FAIL", f"{s} {str(d)[:300]}")
    for e in d["engines"]:
        name = f"{e['id']} 装的是 {e['installed'] or e['version']!r}，最新 {e['latest']}"
        if e["code"] in ("network", "timeout", "rate_limited", "http_error"):
            rec(45, "SKIP", f"{e['id']}：没查到（{e['code']}），联网后再跑 --only 45")
        elif e["code"]:
            rec(45, "SKIP", f"{name}，说不准有没有新版本（{e['code']}）")
        else:
            check(45, e["version"] == engines[e["id"]]["version"] and isinstance(e["newer"], bool) and (e["url"] or "").startswith("https://github.com/"),
                  f"{name}，{'有新版本' if e['newer'] else '不用更新'}", f"{name}：{e}")


def t_other(p):
    unload_all()
    exe = next(e["path"] for e in get("/lmm/status")["engines"] if e["id"] == "llamacpp")
    f = p.all[p.a]["path"]
    size = p.all[p.a]["size_bytes"]
    x = start([exe, "-m", f, "--port", EXT_PORT, "--host", "127.0.0.1", "-c", 4096, "-ngl", 99, "--cache-ram", 0], "other-llama.log")
    try:
        ok = wait(lambda: get("/health", f"http://127.0.0.1:{EXT_PORT}"), 120, 0.5)
        time.sleep(4)
        others = get("/lmm/status")["memory"]["other_programs"]
        s, _, d = call(path_of(p.a) + "/preview", {})
        foot = ""
        if MAC:
            foot = (re.search(r"Footprint: ([\d.]+ \w+)", subprocess.run(["footprint", str(x.pid)], capture_output=True, text=True).stdout) or [None, "?"])[1]
        got = next((o["memory_bytes"] for o in others if o["name"] == "llama.cpp"), 0)
        good = ok and size * 0.8 < got < size * 1.6 + 2 * GIB and d["other_programs_bytes"] >= got * 0.9
        text = f"手动启动的 llama-server 认成“llama.cpp”，算 {got / GIB:.1f} GiB（模型文件 {size / GIB:.1f} GiB，footprint {foot}），预算扣掉 {d.get('other_programs_bytes', 0) / GIB:.1f} GiB"
        if not MAC and size < GIB:
            rec(15, "SKIP", "小模型不到 1 GiB，不会列出")
        else:
            check(15, bool(good), text)
        if ok:
            # Quitting the other program frees its memory at once; a load right after must not be refused for it.
            tight = s == 200 and d["required_bytes"] > d["budget_bytes"]
            stop(x)
            call(path_of(p.a) + "/preview", {})
            s, _, d = call(path_of(p.a) + "/load", {})
            check(15, s == 200, "它一退出马上加载，没有因为它刚才的占用被拒绝" + ("" if tight else "（但这个模型本来就放得下，没测到要点）"), f"它一退出马上加载被拒绝：{s} {str(d)[:300]}")
            unload_all()
    finally:
        stop(x)
    apps = [q.name for r in ("/Applications", HOME / "Applications") if pathlib.Path(r).is_dir() for q in pathlib.Path(r).iterdir()
            if re.search(r"bionic|lm.?studio|ollama|jan\.app|msty|omlx", q.name, re.I)]
    run = sorted({c.split(" --")[0][:110] for _, _, c in ps() if re.search(r"bionic|lm.?studio|ollama|llmster", c, re.I) and "device_test" not in c and "Helper" not in c})
    notes.append(f"装着的其他模型程序：{apps or '无'}；正在运行：{run or '无'}")


def job(jid, secs, until=None):
    end = time.time() + secs
    while time.time() < end:
        j = get(f"/lmm/jobs/{jid}")
        if j["status"] != "running" or until and until(j):
            return j
        time.sleep(0.5)
    raise RuntimeError(f"job {jid} still running after {secs}s: {j.get('detail', {}).get('phase')}")


def t_tune(p):
    for mid, n in ((p.a, A.trials), (p.splash, 3)):
        if not mid:
            continue
        unload_all()
        time.sleep(2)
        t = time.time()
        s, _, d = call(path_of(mid) + "/autotune", {"goal": "speed", "max_trials": n, "repeats": 3})
        if s != 200:
            rec(17, "FAIL", f"{mid} 调参没开始：{s} {str(d)[:200]}")
            continue
        j = job(d["job"], 900)
        r = j.get("result") or {}
        rows, bad = [], []
        for x in r.get("trials", []):
            b = x.get("bench")
            if not b:
                rows.append(f"{x['changed'] or '现在的参数'} 没测成：{str(x['error'])[:160]}")
                continue
            tt = [q["ttft_ms"] for q in b["runs"]]
            rows.append(f"{x['changed'] or '现在的参数'} {b['decode_tps']:.1f} tok/s，首字 {'/'.join(f'{v:.0f}' for v in tt)} ms，峰值 {b['peak_memory_bytes'] / GIB:.1f} GiB")
            if len(tt) > 1 and tt[1] < 0.6 * tt[0]:
                bad.append(f"第二次首字明显变短：{tt}")
            if not 1 < b["decode_tps"] < 1000:
                bad.append(f"速度不合理：{b['decode_tps']}")
            if b.get("prefill_tps") is None or not b["prompt_tokens"] or b["prompt_tokens"] < 500 and MAC:
                notes.append(f"{mid} 测速：prompt_tokens {b['prompt_tokens']}，prefill {b.get('prefill_tps')}")
        mon = (STATE.get("mem") or {}).get(mid)
        peak = next((x["bench"]["peak_memory_bytes"] for x in r.get("trials", []) if x.get("bench")), 0)
        if mon and MAC and not 0.7 < peak / mon < 1.4:
            bad.append(f"峰值 {peak / GIB:.1f} GiB 和监控的 {mon / GIB:.1f} GiB 差太多")
        h = get(path_of(mid) + "/tune-history")["records"]
        ver = h[0]["engine"]["version"] if h else None
        if not ver:
            bad.append("历史里没有引擎版本")
        check(17, j["status"] == "done" and peak and not bad, f"{mid}（{time.time() - t:.0f} 秒，引擎 {ver}，最好第 {r.get('best_index', 0) + 1} 组，监控内存 {(mon or 0) / GIB:.1f} GiB）\n    " + "\n    ".join(rows),
              f"{mid} {j['status']} {str(j.get('error'))[:300]}\n    " + "\n    ".join(bad + rows))
    unload_all()


def begin_tune(p):
    s, _, d = call(path_of(p.a) + "/autotune", {"goal": "speed", "max_trials": 6, "repeats": 3})
    if s != 200:
        raise RuntimeError(f"autotune: {s} {str(d)[:200]}")
    j = job(d["job"], 400, lambda j: len((j.get("detail") or {}).get("trials") or []) >= 1 and j["detail"]["phase"] == "measuring")
    return d["job"], len((j.get("detail") or {}).get("trials") or [])


def t_cancel(p):
    unload_all()
    time.sleep(3)
    before = mem_used()
    jid, n = begin_tune(p)
    t = time.time()
    call(f"/lmm/jobs/{jid}/cancel", {})
    j = job(jid, 60)
    took = time.time() - t
    left = engines_on()
    freed = wait(lambda: mem_used() - before < 1.5 * GIB, 10)
    h = get(path_of(p.a) + "/tune-history")["records"][0]
    kept = len(h["trials"])
    check(18, j["status"] == h["status"] == "cancelled" and took < 17 and not left and freed and kept >= n,
          f"取消后 {took:.1f} 秒引擎退出，内存放掉，测完的 {kept} 组还在历史里", f"{j['status']}/{h['status']} {took:.1f} 秒，残留 {len(left)}，内存还回 {bool(freed)}，留下 {kept}/{n} 组")


# ---- the desktop window, watched through a proxy ----
PROBE = """<script>(async()=>{const g=String(Math.random());const say=(k,v)=>fetch('/__t/say',{method:'POST',body:JSON.stringify({k,v})}).catch(()=>{});
document.addEventListener('visibilitychange',()=>say('visibility',document.hidden));
addEventListener('error',e=>say('error',String(e.message)));addEventListener('unhandledrejection',e=>say('error',String(e.reason)));await say('hello',g);
for(;;){let c;try{c=await (await fetch('/__t/next?g='+g)).json()}catch{await new Promise(r=>setTimeout(r,500));continue}
if(!c.js)continue;let v;try{v=await (0,eval)(c.js)}catch(e){v='ERR '+e}await say('r'+c.id,v===undefined?null:v)}})()</script>"""


class Watch:
    """Sits between the window and modeld. Notes every request with its time and runs snippets in the page."""

    def __init__(self):
        self.reqs, self.said, self.cmds, self.n, self.page = [], [], queue.Queue(), 0, "none"
        w = self

        class H(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *a):
                pass

            def out(self, code, body, ct="application/json"):
                self.send_response(code)
                self.send_header("Content-Type", ct)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def go(self):
                body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
                if self.path == "/__t/say":
                    d = json.loads(body)
                    if d["k"] == "hello":
                        w.page = d["v"]
                    w.said.append((time.time(), d["k"], d["v"]))
                    return self.out(200, b"{}")
                if self.path.startswith("/__t/next"):
                    # Only the newest page gets commands; a closed window may leave a request waiting here.
                    end = time.time() + 20
                    while time.time() < end and self.path.endswith("=" + w.page):
                        with contextlib.suppress(queue.Empty):
                            return self.out(200, json.dumps(w.cmds.get(timeout=0.2)).encode())
                    return self.out(200, b"{}")
                w.reqs.append((time.time(), self.command, self.path, self.headers.get("User-Agent", "")))
                c = http.client.HTTPConnection("127.0.0.1", INNER, timeout=600)
                hs = {k: v for k, v in self.headers.items() if k.lower() not in ("host", "connection", "origin", "accept-encoding")}
                hs["Host"] = f"127.0.0.1:{INNER}"
                if self.headers.get("Origin"):
                    hs["Origin"] = f"http://127.0.0.1:{INNER}"
                c.request(self.command, self.path, body or None, hs)
                r = c.getresponse()
                ct = r.headers.get("Content-Type", "")
                if self.path.split("?")[0] == "/" and "html" in ct:
                    page = r.read().decode().replace("</body>", PROBE + "</body>") if r.status == 200 else r.read().decode()
                    return self.out(r.status, page.encode(), ct)
                if "event-stream" not in ct:
                    return self.out(r.status, r.read(), ct)
                self.send_response(r.status)
                self.send_header("Content-Type", ct)
                self.send_header("Connection", "close")
                self.end_headers()
                self.close_connection = True
                while chunk := r.read1(65536):
                    self.wfile.write(chunk)
                    self.wfile.flush()

            def do_GET(self):
                with contextlib.suppress(OSError, http.client.HTTPException):
                    self.go()

            do_POST = do_PUT = do_DELETE = do_GET

        class S(http.server.ThreadingHTTPServer):
            daemon_threads, allow_reuse_address = True, True

            def handle_error(self, *a):
                pass

        self.srv = S(("127.0.0.1", PORT), H)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def js(self, code, secs=20):
        self.n += 1
        key = f"r{self.n}"
        self.cmds.put({"id": self.n, "js": code})
        v = wait(lambda: next(((x,) for _, k, x in self.said if k == key), None), secs, 0.05)
        return v[0] if v else "TIMEOUT"

    def polls(self, a, b):
        return [q for t, m, q, _ in self.reqs if a <= t <= b and m == "GET" and q.split("?")[0] in ("/lmm/memory", "/lmm/status", "/lmm/models")]

    def close(self):
        self.srv.shutdown()
        self.srv.server_close()


OVER = """(()=>{const out={};for(const s of %s){const e=[...document.querySelectorAll(s)].filter(x=>x.offsetParent);out[s]=e.map(x=>x.scrollWidth-x.clientWidth)}
out.page=document.documentElement.scrollWidth-innerWidth;out.width=innerWidth;return out})()"""


def shell(*args, **env):
    return start([binary("local-model-manager"), *args], "app.log", **{"LMM_CONFIG_DIR": T, "XDG_CONFIG_HOME": XDG, **env})


def quit_app(app, secs=30):
    if alive(app):
        with contextlib.suppress(RuntimeError):
            app_do(app.pid, "quit")
        if not wait(lambda: not alive(app), secs):
            stop(app, signal.SIGTERM)


def windows(pid, layer=0):
    """How many windows of a process are on the screen, or None if the system doesn't say. Needs no permission.
    Icons in the menu bar are in layer 25."""
    if not MAC:
        if layer or not shutil.which("xdotool"):
            return None
        return len(subprocess.run(["xdotool", "search", "--onlyvisible", "--pid", str(pid)], capture_output=True, text=True).stdout.split())
    ok, out = jxa("const all=ObjC.deepUnwrap(ObjC.castRefToObject($.CGWindowListCopyWindowInfo(1,0)));"
                  f"String(all.filter(w=>w.kCGWindowOwnerPID=={pid}&&w.kCGWindowLayer=={layer}).length)")
    return int(out) if ok and out.isdigit() else None


def t_window(p):
    """modeld on the inner port, the watching proxy on the configured one, and the desktop app attached to it."""
    set_port(INNER)
    d = modeld(port=INNER, log="modeld-window.log")
    set_port(PORT)
    w = Watch()
    if MAC:
        # Wakes the display (not a locked session), or the system calls every window hidden.
        children.append(subprocess.Popen(["caffeinate", "-u", "-t", "180"]))
    app = shell()
    inner = f"http://127.0.0.1:{INNER}"
    try:
        if not wait(lambda: any(k == "hello" for _, k, _ in w.said), 40):
            return rec(3, "FAIL", "桌面窗口 40 秒内没有打开页面，看 app.log")
        time.sleep(3)
        app_do(app.pid, "show")
        time.sleep(1.5)
        hidden = w.js("document.hidden")
        if hidden is not False:
            rec(3, "SKIP", f"窗口打开了但系统说它不可见（document.hidden = {hidden}），多半是屏幕锁着或睡眠，隐藏和恢复没法测")
        t = time.time()
        time.sleep(6)
        shown = len(w.polls(t, time.time()))
        # 2: a client asks for a model that isn't loaded; the page must refresh right after the event.
        t = time.time()
        ev = Events(inner)
        th = threading.Thread(target=chat, args=(p.a,), kwargs={"n": 8, "base": inner}, daemon=True)
        th.start()
        e = ev.find("model_loading", t, p.a, 20)
        r = wait(lambda: next((x for x, m, q, _ in w.reqs if e and x >= e[0] - 0.05 and q == "/lmm/models"), None), 5, 0.05)
        time.sleep(0.4)
        card = w.js(f"(()=>{{const b=document.querySelector('[data-pin={json.dumps(p.a)}]');const c=b&&b.closest('.card,.model,article,li,section');return c?c.innerText.slice(0,300):'no card'}})()")
        th.join(200)
        re2 = ev.find("model_ready", t, p.a, 5)
        time.sleep(0.8)
        card2 = w.js("[...document.querySelectorAll('.model-residency')].map(x=>x.parentElement.innerText.slice(0,200)).join('|')")
        if hidden is False:
            check(2, bool(e and r and r - e[0] < 1), f"真窗口里：事件到达 {(r - e[0]) * 1000:.0f} 毫秒后页面重新读取，卡片显示：{str(card).splitlines()[:6]}" if e and r else "窗口没有按事件刷新", f"窗口 {r and r - e[0]:.2f} 秒后才刷新" if e and r else "窗口没有按事件刷新")
        notes.append(f"加载完成后的卡片：{str(card2)[:200]!r}")
        # 3: hidden: no polling; an event while hidden is caught up on when it comes back.
        if hidden is False:
            time.sleep(1)
            app_do(app.pid, "hide")
            v = wait(lambda: next((x for x, k, h in w.said if k == "visibility" and h is True and x > t), None), 5)
            t1 = time.time() + 1
            time.sleep(3)
            unload_all(inner)
            time.sleep(9)
            quiet = w.polls(t1, time.time())
            # A window that comes back behind others is still hidden to the system, and the page rightly rests.
            # So measure from the moment the page itself can be seen, and ask again when another app stays in front.
            for _ in range(4):
                t2 = time.time()
                app_do(app.pid, "show")
                seen = wait(lambda: next((x for x, k, h in w.said if k == "visibility" and h is False and x > t2), None), 4, 0.05)
                if seen or w.js("document.hidden") is False:
                    break
            back = wait(lambda: next((x for x, m, q, _ in w.reqs if x > t2 and q == "/lmm/models"), None), 5, 0.05)
            time.sleep(0.6)
            stale = w.js("document.querySelectorAll('.model-residency').length")
            still = w.js("document.hidden")
            if still is not False:
                rec(3, "SKIP", f"恢复窗口后系统还说它看不见（document.hidden = {still}），多半是别的窗口盖在上面，恢复后的刷新没法测；隐藏期间轮询 {len(quiet)} 次")
            else:
                check(3, bool(v) and not quiet and bool(back) and stale == 0, f"打开时 6 秒轮询 {shown} 次；隐藏后 11 秒 0 次；恢复后 {(back - t2) * 1000:.0f} 毫秒补上刷新，隐藏期间卸载的模型已经更新" if back else "",
                      f"visibilitychange 触发：{bool(v)}；隐藏期间仍有 {len(quiet)} 次轮询 {quiet[:4]}；恢复后刷新：{bool(back)}；卡片上还有 {stale} 个旧状态")
        # Layout in the real WebView.
        w.js("location.hash='#models'")
        call("/lmm/settings", {"residency": {"idle_unload_minutes": 30}}, "PUT", base=inner)
        chat(p.a, n=8, base=inner)
        time.sleep(1.5)
        a = w.js(OVER % json.dumps([".model-residency", ".model-residency span"]))
        call("/lmm/settings", {"residency": {"idle_unload_minutes": 0}}, "PUT", base=inner)
        w.js(f"openDrawer({json.dumps(p.a)},'tune')")
        time.sleep(1.5)
        w.js("document.querySelectorAll('#tune-history [data-rec]').forEach(b=>b.click())")
        b = w.js(OVER % json.dumps([".tune-table", "#d-body", "#tune-history"]))
        w.js("document.querySelector('#d-close').click();location.hash='#usage'")
        time.sleep(1.5)
        c = w.js(OVER % json.dumps([".mon-table", "#view-usage", "#usage-rows"]))
        over = [f"{n} {k} 超出 {max(v)} 像素" for n, r in (("卡片", a), ("调参表", b), ("用量", c)) if isinstance(r, dict) for k, v in r.items() if isinstance(v, list) and v and max(v) > 1]
        broken = [r for r in (a, b, c) if not isinstance(r, dict)]
        errs = [v for _, k, v in w.said if k == "error"]
        check(17, not over and not broken and not errs, f"真窗口（宽 {a.get('width') if isinstance(a, dict) else '?'}）里调参表、卡片倒计时和用量页都没有超出，页面没有脚本错误", f"{over} {broken} 脚本错误 {errs[:3]}")
        # 8: theme clicked in the window, app restarted.
        w.js("document.querySelector('#theme [data-theme=dark]').click()")
        time.sleep(1)
        saved = (json.loads((T / "settings.json").read_text()).get("ui") or {}).get("theme")
        w.js("localStorage.removeItem('theme')")
        app_do(app.pid, "quit")
        q = wait(lambda: not alive(app), 10)
        w.said.clear()
        app = shell()
        wait(lambda: any(k == "hello" for _, k, _ in w.said), 40)
        time.sleep(2)
        now = w.js("document.documentElement.dataset.theme")
        check(8, bool(q) and saved == "dark" and now == "dark", "窗口里切成深色，清掉网页自己的缓存再重开，仍是深色（主题存在配置里）", f"settings.json 里是 {saved}，重开后是 {now}")
        w.js("document.querySelector('#theme [data-theme=system]').click()")
        time.sleep(0.5)
    finally:
        if alive(app):
            with contextlib.suppress(RuntimeError):
                app_do(app.pid, "quit")
            if not wait(lambda: not alive(app), 15):
                stop(app, signal.SIGTERM)
        w.close()
        stop(d)


def t_quit(p):
    """The desktop app with the gateway inside it, as the user runs it."""
    set_port(PORT)
    app = shell()
    if not wait(lambda: get("/lmm/status"), 60):
        return rec(1, "FAIL", "桌面程序 60 秒内没有起来，看 app.log")
    try:
        if want(1, 25):
            time.sleep(3)
            before = get("/lmm/usage")["totals"]["requests"]
            chat(p.a, n=8)
            time.sleep(4)
            t = time.time()
            app_do(app.pid, "quit")
            gone = wait(lambda: not alive(app), 40, 0.05)
            took = time.time() - t
            left = engines_on()
            check(1, bool(gone) and took < 4 and not left, f"加载着模型时退出（和 Cmd+Q 走同一条路）：{took:.1f} 秒，引擎一起退出", f"退出：{bool(gone)}，{took:.1f} 秒，残留引擎 {len(left)}")
            app = shell()
            wait(lambda: get("/lmm/status"), 60)
            u = get("/lmm/usage")
            check(25, u["totals"]["requests"] == before + 1 > 1 and u["retention"]["saved"], f"用量页：重启后 {u['totals']['requests']} 条请求都在，{len(u['by_model'])} 个模型，{len(u['by_device'])} 个来源", f"重启前 {before + 1}，重启后 {u['totals']['requests']}，{u['retention']}")
        if want(38):
            time.sleep(2)
            chat(p.a, n=8)
            s = Stream(p.a, "从 1 数到 2000，每个数字单独一行，不要停。", 4000)
            wait(lambda: s.first, 60)
            time.sleep(1)
            t = time.time()
            app_do(app.pid, "quit")
            gone = wait(lambda: not alive(app), 60, 0.05)
            took = time.time() - t
            left = engines_on()
            check(38, bool(gone) and took < 10 and not left, f"回答到一半时退出：{took:.1f} 秒，没有残留引擎（以前要等 20 秒）", f"退出 {bool(gone)} {took:.1f} 秒，残留 {len(left)}，流 {s.pieces} 段 {s.error}")
            app = shell()
            wait(lambda: get("/lmm/status"), 60)
        if want(19):
            time.sleep(2)
            jid, n = begin_tune(p)
            t = time.time()
            app_do(app.pid, "quit")
            gone = wait(lambda: not alive(app), 40, 0.05)
            took = time.time() - t
            time.sleep(1)
            left = engines_on()
            app = shell()
            wait(lambda: get("/lmm/status"), 60)
            h = get(path_of(p.a) + "/tune-history")["records"][0]
            kept = len(h["trials"])
            check(19, bool(gone) and took < 20 and not left and h["status"] == "cancelled" and kept >= n, f"调参中途退出：{took:.1f} 秒，没有残留引擎，重开后历史里有“已取消”，保住 {kept} 组",
                  f"退出 {bool(gone)} {took:.1f} 秒，残留 {len(left)}，历史 {h['status']}，{kept}/{n} 组")
    finally:
        if alive(app):
            with contextlib.suppress(RuntimeError):
                app_do(app.pid, "quit")
            if not wait(lambda: not alive(app), 30):
                stop(app, signal.SIGTERM)


TRAY = """on run argv
  tell application "System Events" to tell (first process whose unix id is (item 1 of argv as integer))
    set icon to menu bar item 1 of menu bar 2
    ignoring application responses
      click icon
    end ignoring
    delay 1
    set found to name of menu items of menu 1 of icon
    perform action "AXCancel" of menu 1 of icon
  end tell
  set text item delimiters to linefeed
  return found as text
end run"""


def tray_menu(pid):
    """What the menu says, or None. Reading another app's menu needs the Accessibility permission. It is
    only used when the terminal has it already, because asking would put up a system dialog."""
    if not MAC or jxa("ObjC.import('ApplicationServices');String($.AXIsProcessTrusted())") != (True, "true"):
        return None
    with contextlib.suppress(subprocess.TimeoutExpired):
        r = subprocess.run(["osascript", "-e", TRAY, str(pid)], capture_output=True, text=True, timeout=30)
        if r.returncode == 0:
            return [l for l in r.stdout.splitlines() if l and l != "missing value"]
        notes.append(f"菜单没读出来：{r.stderr.strip()[:200]}")
    return None


def t_tray(p):
    """The desktop app with its own gateway: the menu bar, and a load that fails while nobody looks."""
    set_port(PORT)
    app = shell()
    try:
        if not wait(lambda: get("/lmm/status"), 60):
            return rec(42, "FAIL", "桌面程序 60 秒内没有起来，看 app.log")
        if want(42):
            load(p.a)
            time.sleep(1.5)
            icons, menu = windows(app.pid, 25), tray_menu(app.pid)
            if menu is None:
                rec(42, "SKIP", ("菜单栏里有图标" if icons else "看不出菜单栏里有没有图标") + f"，菜单内容要看一眼：应有“{p.a} · 运行中”“复制接口地址”“卸载全部模型”，用过别的模型时还有“最近使用”。给终端开辅助功能权限后能自动读")
            else:
                loaded = [l for l in menu if l.endswith(" · 运行中") and p.a.startswith(l.rsplit(" · ", 1)[0].split("…")[0])]  # a long name is cut in the middle
                check(42, bool(loaded) and {"显示窗口", "复制接口地址", "卸载全部模型", "卸载全部模型并退出"} <= set(menu), f"菜单：{menu}")
            unload_all()
        if want(43):
            app_do(app.pid, "hide")
            time.sleep(1.5)
            log = T / "logs/app.log"
            before = log.stat().st_size
            on = get("/lmm/status")["desktop"]["notify_failures"]
            # Only in this one load, nothing is saved.
            call(path_of(p.a) + "/load", {"params": {"extra_args": ["--lmm-device-test-no-such-option"]}})
            failed = wait(lambda: (models()[p.a]["instance"] or {}).get("state") == "failed", 60)
            time.sleep(2)
            said = [l for l in log.read_bytes()[before:].decode("utf-8", "replace").splitlines() if "notification" in l]
            if not on:
                rec(43, "SKIP", "这个通知在设置里关着")
            else:
                check(43, bool(failed) and not said, "窗口隐藏时有一次加载失败，发通知没有报错。有没有弹出来要看一眼（没装成 .app 的测试程序会显示成“终端”发的）",
                      f"加载失败了：{bool(failed)}，日志：{said[:3]}")
            app_do(app.pid, "show")
            unload_all()
    finally:
        quit_app(app)


def launchctl(*args):
    return subprocess.run(["launchctl", *args], capture_output=True, text=True, check=False)


def t_login(p):
    """The page's switch with a home folder of its own, so the real login entries aren't touched. Then the
    entry it wrote is started once by launchd under another name, without waiting for a real login."""
    home = T / "login-home"
    (home / "Library").mkdir(parents=True)
    entry = home / ("Library/LaunchAgents/Local Model Manager.plist" if MAC else ".config/autostart/Local Model Manager.desktop")
    set_port(INNER)
    d = modeld(port=INNER, log="modeld-window.log")
    set_port(PORT)
    w = Watch()
    app = shell(HOME=home, XDG_CONFIG_HOME=home / ".config")
    text = None
    try:
        if not wait(lambda: any(k == "hello" for _, k, _ in w.said), 40):
            return rec(41, "FAIL", "桌面窗口 40 秒内没有打开页面，看 app.log")
        ask = lambda name, args="{}": w.js(f"window.__TAURI__.core.invoke('{name}',{args})")
        was = ask("desktop_state")
        if isinstance(was, dict) and was["autostart_unavailable"]:
            return rec(41, "SKIP", f"程序在外接磁盘或安装包里，不能登录时启动（{was['autostart_unavailable']}）")
        on = ask("desktop_autostart", "{on:true}")
        text = entry.read_bytes() if entry.exists() else None
        now = ask("desktop_state")
        off = ask("desktop_autostart", "{on:false}")
        states = [x.get("autostart") if isinstance(x, dict) else x for x in (was, now)]
        ok = states == [False, True] and on is True and off is False and text and not entry.exists()
    finally:
        quit_app(app)
        w.close()
        stop(d)
    if text and MAC:
        plist = plistlib.loads(text)
        cmd = plist["ProgramArguments"]
        ok = ok and [plist.get(k) for k in ("RunAtLoad", "ProcessType", "AbandonProcessGroup")] == [True, "Interactive", True]
    else:
        cmd = (re.search(rb"(?m)^Exec=(.*)$", text or b"") or [b"", b""])[1].decode().split()
    ok = ok and cmd[1:] == ["--hidden"] and os.path.realpath(cmd[0]) == os.path.realpath(binary("local-model-manager"))
    check(41, bool(ok) and file_hash(LOGIN) == STATE["login"], "开关打开后写好登录项，带 --hidden，关掉后删掉；用的是临时的个人目录，真的登录项没动",
          f"状态 {states}，打开 {on}，关闭 {off}，命令 {cmd}，登录项：{(text or b'').decode('utf-8', 'replace')[:600]}")
    if ok:
        start_by_login(plist if MAC else None, cmd)


def start_by_login(plist, cmd):
    if MAC:
        # A name of its own, and the copied settings instead of the real ones.
        f = T / "login.plist"
        f.write_bytes(plistlib.dumps({**plist, "Label": AGENT.rsplit("/", 1)[1], "EnvironmentVariables": {"LMM_CONFIG_DIR": str(T)}}))
        f.chmod(0o600)
        r = launchctl("bootstrap", AGENT.rsplit("/", 1)[0], str(f))
        if r.returncode:
            return rec(41, "SKIP", f"launchd 没有接受测试用的登录项：{r.stderr.strip()[:200]}")
        said = launchctl("print", AGENT).stdout
        pid = int((re.search(r"(?m)^\s*pid = (\d+)", said) or [0, 0])[1])
        notes.append("launchd 按什么类型运行登录项：" + (re.search(r"spawn type = (.*)", said) or ["", "没有写"])[1])
    else:
        pid = start(cmd, "app.log", LMM_CONFIG_DIR=T, XDG_CONFIG_HOME=XDG).pid
    try:
        if not wait(lambda: get("/lmm/status"), 60):
            return rec(41, "FAIL", "按登录项启动后 60 秒内没有起来，看 ~/lmm-device-test/app.log")
        time.sleep(2)
        idle = not engines_on()
        seen = [windows(pid)]
        for args in (["--hidden"], []):  # the login entry coming late, then the user opening the app
            second = shell(*args)
            if not wait(lambda: not alive(second), 20):
                stop(second, signal.SIGTERM)
                return rec(41, "FAIL", "第二次打开时没有交给已经在运行的那个")
            time.sleep(1.5)
            seen.append(windows(pid))
        t = time.time()
    finally:
        if MAC:
            launchctl("bootout", AGENT)
        else:
            os.kill(pid, signal.SIGTERM)
    gone = wait(lambda: not any(x == pid and "defunct" not in c for x, _, c in ps()), 40)
    took = time.time() - t
    if None in seen:
        return rec(41, "SKIP", f"系统没有告诉窗口在不在屏幕上，要看一眼：按登录项启动不弹窗口，再点应用图标才出现。退出 {bool(gone)}")
    check(41, idle and seen[:2] == [0, 0] and seen[2] > 0 and gone and not engines_on(), f"按登录项启动不弹窗口、不加载模型；再启动一次仍不弹；自己打开时窗口出现；注销时 {took:.1f} 秒退出",
          f"窗口数 {seen}（应为 0、0、1），没有加载模型 {idle}，退出 {bool(gone)}")


def t_update(p):
    """The real .app, in a build of its own: from the old identifier's theme to an installed update."""
    cli = subprocess.run(["cargo", "tauri", "--version"], capture_output=True, text=True, cwd=REPO).stdout.strip() if MAC else ""
    version = [int(n) for n in re.findall(r"\d+", cli)[:2]]
    if version < [2, 13]:
        return rec(36, "SKIP", f"要在 Mac 上跑，还要 Tauri CLI 2.13 以上（现在是 {cli or '没有'}）")
    # The theme of 1.1.1 is stored per address, port included, so this needs the port it used.
    with socket.socket() as s:
        own = [] if s.connect_ex(("127.0.0.1", 11500)) == 0 else ["--port", "11500"]
    log = NOTES / "update.log"
    with log.open("w") as f:
        done = subprocess.run([sys.executable, REPO / "tools/release/try_update.py", "--auto", *own], stdout=f, stderr=subprocess.STDOUT, timeout=1800)
    lines = log.read_text(errors="replace").splitlines()
    said = [l for l in lines if l.startswith(("ok: ", "FAIL: "))]
    check(36, done.returncode == 0, "下载、校验、替换、重启都成功：" + "；".join(said), "；".join(said) or "看 ~/lmm-device-test/update.log：" + " | ".join(lines[-12:])[-900:])
    info = {l[6:].split("=", 1)[0]: l.split("=", 1)[1] for l in lines if l.startswith("info: ") and "=" in l}
    if own and info.get("copied") == "True" and info.get("theme") not in (None, "None"):
        rec(37, "PASS", f"旧标识下的网页存储复制过来了，主题 {info['theme']} 也进了新配置")
    else:
        rec(37, "SKIP", f"没法判断：{info}（旧版没选过主题、或没有旧存储时就是这样）")


# ---- clean-up ----
RESIDUE = [HOME / "Library" / d / "local-model-manager" for d in ("WebKit", "Caches", "HTTPStorages")]


def cleanup():
    if MAC:
        launchctl("bootout", AGENT)  # nothing is left of it unless the test was cut short
    for p in children:
        if alive(p):
            stop(p, signal.SIGTERM, 25)
    left = wait(lambda: not engines_on() or None, 15)
    if not left:
        rec(0, "FAIL", f"收尾时还有引擎进程：{[c[:100] for _, c in engines_on()]}")
    bad = []
    if digest(SRC) != STATE["src"]:
        now = digest(SRC)
        bad.append("正式配置有变化：" + str([k for k in {*now, *STATE["src"]} if now.get(k) != STATE["src"].get(k)]))
    for f, h in STATE.get("opencode", {}).items():
        if hashlib.sha256(f.read_bytes()).hexdigest() != h:
            bad.append(f"{f.name} 有变化")
    if STATE.get("webui") and webui_config(STATE["webui"][0]) != STATE["webui"][1]:
        bad.append("Open WebUI 设置有变化")
    if file_hash(LOGIN) != STATE["login"]:
        bad.append("登录项有变化")
    if MAC:
        # Set for the test build only; the installed app would otherwise open the wrong settings.
        subprocess.run(["launchctl", "unsetenv", "LMM_CONFIG_DIR"], check=False)
    for d in (T, T2, XDG):
        shutil.rmtree(d, ignore_errors=True)
    for d in STATE.get("residue", []):
        shutil.rmtree(d, ignore_errors=True)
    if STATE.get("quit"):
        subprocess.run(["open", A.installed, *(["--args", "--hidden"] if STATE["hidden"] else [])])
        old = "http://127.0.0.1:11500"
        st = wait(lambda: get("/lmm/status", old), 60)
        if not st:
            bad.append("已装的 app 没有重新打开")
        else:
            for mid in STATE["loaded"]:
                s, _, d = call(path_of(mid) + "/load", {}, base=old)
                notes.append(f"按原样重新加载 {mid}：{s}")
            time.sleep(3)
            if sorted(models(old)) != STATE["ids"] or st["version"] != STATE["version"] or st["config_issues"]:
                bad.append(f"重开后和之前不一样：{st['version']} {st['config_issues']}")
            if digest(SRC) != STATE["src"]:
                bad.append("重开后正式配置有变化（可能是 app 自己写的）")
    check(0, not bad, "正式配置、OpenCode 和 Open WebUI 设置没变，测试副本已删" + (f"，{STATE['version']} 已重新打开" if STATE.get("quit") else "，已装的 app 原本没开，没去动它" if not STATE.get("running") else ""), "；".join(bad))


def report():
    order = {"FAIL": 0, "SKIP": 1, "PASS": 2}
    rs = sorted(results, key=lambda r: (order[r["verdict"]], r["item"]))
    n = {v: sum(r["verdict"] == v for r in results) for v in order}
    text = [f"# 真机测试结果：通过 {n['PASS']}，没过 {n['FAIL']}，没测到 {n['SKIP']}（{(time.time() - T0) / 60:.0f} 分钟）", ""]
    text += [f"[{r['verdict']}] #{r['item']} {NAMES[r['item']]}：{r['text']}" for r in rs]
    text += ["", "备注："] + ["- " + x for x in notes]
    body = "\n".join(text).replace(str(HOME), "~")
    (NOTES / "result.md").write_text(body + "\n")
    (NOTES / "result.json").write_text(json.dumps({"results": results, "notes": notes, "cache": cache_seen}, ensure_ascii=False, indent=1).replace(str(HOME), "~"))
    print("\n" + "=" * 70 + "\n" + body + "\n" + "=" * 70)


def step(items, fn, *a):
    if not want(*items):
        return
    say("----", fn.__name__)
    try:
        fn(*a)
    except (Exception, SystemError) as e:
        rec(items[0], "FAIL", f"{fn.__name__} 出错：{e!r}"[:700])
        traceback.print_exc()


def main():
    for b in ("modeld",) + (() if A.no_app else ("local-model-manager",)):
        if not binary(b).exists():
            sys.exit(f"先编译：缺 {binary(b)}")
    for port in (PORT, INNER, PORT2, EXT_PORT):
        with socket.socket() as s:
            if s.connect_ex(("127.0.0.1", port)) == 0:
                sys.exit(f"停下：端口 {port} 被占用")
    signal.signal(signal.SIGTERM, lambda *a: sys.exit("收到 SIGTERM"))
    STATE["residue"] = [d for d in RESIDUE if not d.exists()]
    try:
        prepare()
        d = modeld()
        ev = Events(B)
        p = pick()
        if not p.a:
            raise RuntimeError("没有放得下的 llama.cpp 模型：" + json.dumps(notes, ensure_ascii=False))
        step([9, 13], t_upgrade, p)
        step([14], t_cache, p)
        step([44], t_library, p)
        step([45], t_engine_updates, p)
        step([2, 20], t_autoload_keepalive, p, ev)
        step([16], t_switch, p)
        step([21], t_residency, p, ev)
        step([22], t_wait, p)
        step([40], t_give_up, p)
        step([24, 17], t_speed, p)
        step([46], t_splash, p)
        step([12], t_lan)
        step([23], t_embed, p)
        step([32], t_beside, p)
        step([33], t_networks, p)
        step([34], t_pair, p)
        step([10], t_rename, p)
        step([15], t_other, p)
        step([17], t_tune, p)
        step([18], t_cancel, p)
        step([14], t_cache_log)
        ev.stop = True
        unload_all()
        say("modeld 退出用时", f"{stop(d):.1f} 秒")
        if not A.no_app:
            step([3, 2, 8, 17, 21, 25], t_window, p)
            step([1, 19, 25, 38], t_quit, p)
            step([42, 43], t_tray, p)
            step([41], t_login, p)
            step([36, 37], t_update, p)
    except (Exception, SystemExit, KeyboardInterrupt) as e:
        rec(0, "FAIL", f"测试中断：{e!r}"[:700])
        traceback.print_exc()
    finally:
        cleanup()
        report()


main()
