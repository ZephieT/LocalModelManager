#!/usr/bin/env bash
# Upgrade and downgrade check for the config directory: an older modeld writes
# settings, the current one reads and saves them, the older one starts again on
# the result. Uses the fake engine and the tiny GGUF in a throw-away directory.
#
#   tools/smoke/upgrade.sh                  # builds v1.1.1 once (cached in target/upgrade-smoke)
#   tools/smoke/upgrade.sh --old <modeld>   # any older modeld binary
#   OLD_TAG=v1.1.0 tools/smoke/upgrade.sh
#
# Needs git, cargo, curl, jq and python3. Not run in CI.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
old_tag="${OLD_TAG:-v1.1.1}"
old_bin=""
while [ $# -gt 0 ]; do
  case "$1" in
    --old) old_bin="$2"; shift 2 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done

cache="$repo/target/upgrade-smoke"
if [ -z "$old_bin" ]; then
  src="$cache/src-$old_tag"
  if [ ! -d "$src" ]; then
    git -C "$repo" rev-parse -q --verify "refs/tags/$old_tag" >/dev/null || git -C "$repo" fetch -q origin "refs/tags/$old_tag:refs/tags/$old_tag"
    git -C "$repo" worktree add -q --detach "$src" "$old_tag"
  fi
  echo "building modeld $old_tag (cached after the first run)"
  (cd "$src" && CARGO_TARGET_DIR="$cache/target" cargo build -q --locked -p modeld)
  old_bin="$cache/target/debug/modeld"
fi
echo "building current modeld"
(cd "$repo" && cargo build -q --locked -p modeld)
new_bin="${CARGO_TARGET_DIR:-$repo/target}/debug/modeld"

cfg="$(mktemp -d)"
pid=""
cleanup() {
  if [ -n "$pid" ]; then kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; fi
  rm -rf "$cfg"
}
trap cleanup EXIT
mkdir -p "$cfg/engines" "$cfg/models"
cp "$here/fake.toml" "$cfg/engines/"
cp "$here/tiny-test-Q4_K_M.gguf" "$cfg/models/"
chmod +x "$here/fake-engine"
port="${PORT:-11598}"
cat > "$cfg/config.toml" <<TOML
gateway_port = $port
backend_port_start = 18590
model_dirs = ["$cfg/models"]
probe_ports = []
[engine_paths]
fake = "$here/fake-engine"
TOML
base="http://127.0.0.1:$port"
model="tiny-test-q4_k_m"

start() {
  LMM_CONFIG_DIR="$cfg" HOME="$cfg" XDG_CONFIG_HOME="$cfg" HF_HUB_CACHE="$cfg/hf" LLAMA_CACHE="$cfg/llama" \
    "$1" >"$cfg/$2.log" 2>&1 &
  pid=$!
  for _ in $(seq 150); do
    curl -sf "$base/lmm/status" >/dev/null && return 0
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.1
  done
  echo "FAIL: $2 did not start"; cat "$cfg/$2.log"; exit 1
}
stop() {
  kill "$pid"; wait "$pid" 2>/dev/null || true; pid=""
}
put() { curl -sf -X PUT -H 'Content-Type: application/json' -d "$2" "$base$1"; }
post() { curl -sf -X POST -H 'Content-Type: application/json' -d "$2" "$base$1"; }
check() {
  if ! eval "$2"; then echo "FAIL: $1"; exit 1; fi
  echo "ok: $1"
}
chat() {
  curl -sf "$base/v1/chat/completions" -H 'Content-Type: application/json' \
    -d "{\"model\":\"$model\",\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}]}" | jq -e '.choices[0].message.content' >/dev/null
}
# Runs Python on the fake Open WebUI database.
webui() { { echo 'import json, sqlite3, sys; db = sqlite3.connect(sys.argv[1]); model = sys.argv[2]'; cat; echo 'db.commit()'; } | python3 - "$cfg/webui.db" "$model"; }
webui_threshold() { webui <<<'print(json.dumps(json.loads(db.execute("SELECT params FROM model WHERE id=?", [model]).fetchone()[0]).get("compact_token_threshold")))'; }
opencode_limit() { jq ".providers.lmm.models[\"$model\"].limit$1" "$cfg/opencode/opencode.json"; }
no_issues() { [ "$(curl -sf "$base/lmm/status" | jq '.config_issues | length')" = 0 ]; }

echo "--- $old_tag writes the config"
start "$old_bin" old1
put /lmm/settings '{"max_loaded_models":1,"auto_load":true}' >/dev/null
put "/lmm/models/$model/profile" '{"load":{"ctx_size":2048},"sampling":{"temperature":0.3},"idle_unload_minutes":5}' >/dev/null
check "old: load and chat" chat
webui <<'PY'
db.executescript("""
CREATE TABLE config(key TEXT PRIMARY KEY, value JSON NOT NULL, updated_at INTEGER);
CREATE TABLE user(id TEXT, role TEXT);
CREATE TABLE chat(id TEXT);
CREATE TABLE model(id TEXT PRIMARY KEY, user_id TEXT, name TEXT, base_model_id TEXT, params TEXT, meta TEXT,
  version_id TEXT, is_active INTEGER, created_at INTEGER, updated_at INTEGER);
CREATE TABLE model_history(id TEXT PRIMARY KEY, model_id TEXT, parent_id TEXT, snapshot JSON, user_id TEXT,
  commit_message TEXT, created_at INTEGER);
INSERT INTO user VALUES('user', 'admin');
INSERT INTO config VALUES('openai.enable', 'true', 1), ('openai.api_base_urls', '[]', 1), ('openai.api_keys', '[]', 1),
  ('openai.api_configs', '{}', 1), ('chat.context_compaction.enable', 'true', 1), ('chat.context_compaction.token_cap', '4096', 1);
""")
db.execute("INSERT INTO model(id, user_id, name, params, meta, version_id, is_active) VALUES(?, 'user', 'Test', '{\"temperature\":0.5}', '{}', 'v0', 1)", [model])
PY
put /lmm/clients/open-webui/database "{\"path\":\"$cfg/webui.db\"}" >/dev/null
put /lmm/clients/open-webui '{"auto_sync":true}' >/dev/null
put /lmm/clients/opencode '{"auto_sync":true}' >/dev/null
# 1.2 stopped setting compaction thresholds, so an older 1.2 has none to hand back.
thresholds=""
case "$(curl -sf "$base/lmm/status" | jq -r .version)" in 1.0.*|1.1.*) thresholds=1 ;; esac
if [ -n "$thresholds" ]; then
  put /lmm/clients/compaction "{\"thresholds\":{\"$model\":1000}}" >/dev/null
  check "old: threshold written to both clients" '[ "$(webui_threshold)" = 1000 ] && [ "$(opencode_limit .input)" != null ]'
  # A cap below the saved threshold used to stop the whole Open WebUI sync.
  webui <<<"db.execute(\"UPDATE config SET value='500' WHERE key='chat.context_compaction.token_cap'\")"
  check "old: the threshold blocks the sync" '[ "$(curl -sf "$base/lmm/clients/open-webui" | jq -r .state)" = limited ]'
fi
check "old: no config issues" no_issues
stop
[ -z "$thresholds" ] || check "old: settings.json has no schema version" '! jq -e .schema_version "$cfg/settings.json" >/dev/null'

echo "--- current version reads it"
start "$new_bin" new1
status="$(curl -sf "$base/lmm/status")"
check "new: no config issues" '[ "$(jq ".config_issues | length" <<<"$status")" = 0 ]'
check "new: not marked newer" '[ "$(jq .config_schema.newer <<<"$status")" = false ]'
check "new: api version reported" '[ "$(jq .api_version <<<"$status")" -ge 2 ]'
check "new: saved parameters kept" '[ "$(curl -sf "$base/lmm/models/$model/profile" | jq .sampling.temperature)" = 0.3 ]'
for _ in $(seq 50); do [ "$(webui_threshold)" = null ] && [ "$(opencode_limit .input)" = null ] && break; sleep 0.1; done
check "new: threshold handed back to both clients" '[ "$(webui_threshold)" = null ] && [ "$(opencode_limit .input)" = null ]'
check "new: real capacity synced" '[ "$(opencode_limit .context)" = 2048 ]'
check "new: Open WebUI in sync" '[ "$(curl -sf "$base/lmm/clients/open-webui" | jq -r .state)" = current ]'
check "new: load and chat" chat
put /lmm/settings '{"ui":{"theme":"dark"}}' >/dev/null
check "new: theme saved" '[ "$(curl -sf "$base/lmm/status" | jq -r .ui.theme)" = dark ]'
put /lmm/settings '{"residency":{"idle_unload_minutes":30}}' >/dev/null
put "/lmm/models/$model/pin" '{"pinned":true}' >/dev/null
stop
# Settings only this version knows, and what an update that was cut short leaves.
# The fake engine isn't a built-in one, so its model can't be shared here.
echo '{"enabled":false,"models":{},"devices":{},"tailscale":true,"ipv6":true}' > "$cfg/sharing.json"
echo '{"from":"1.2.0","to":"1.2.1"}' > "$cfg/update.json"
printf '\n[residency]\nembedding_slot = false\n' >> "$cfg/config.toml"
check "new: settings.json has schema version and ui" 'jq -e ".schema_version == 2 and .ui.theme == \"dark\" and .max_loaded_models == 1" "$cfg/settings.json" >/dev/null'
check "new: requests recorded" '[ "$(python3 -c "import sqlite3,sys; print(sqlite3.connect(sys.argv[1]).execute(\"select count(*) from requests\").fetchone()[0])" "$cfg/requests.db")" -ge 1 ]'
check "new: model id pinned" 'jq -e ".pinned[\"$model\"]" "$cfg/model-ids.json" >/dev/null'
check "new: residency settings saved" 'jq -e ".residency.idle_unload_minutes == 30 and .residency.pinned == [\"$model\"]" "$cfg/settings.json" >/dev/null'

echo "--- $old_tag starts again on the result"
start "$old_bin" old2
check "old again: no config issues" no_issues
check "old again: saved parameters kept" '[ "$(curl -sf "$base/lmm/models/$model/profile" | jq .sampling.temperature)" = 0.3 ]'
check "old again: load and chat" chat
check "old again: sharing settings read" 'curl -sf "$base/lmm/sharing" | jq -e ".enabled == false and .errors == []" >/dev/null'
stop

echo "--- a newer version's files"
python3 - "$cfg/settings.json" <<'PY'
import json, sys
p = sys.argv[1]
s = json.load(open(p))
s["schema_version"] = 99
s["from_the_future"] = {"keep": True}
json.dump(s, open(p, "w"))
PY
start "$new_bin" new2
check "newer: no config issues" no_issues
check "newer: usage history kept" '[ "$(curl -sf "$base/lmm/usage" | jq .totals.requests)" -ge 1 ]'
check "newer: marked newer" '[ "$(curl -sf "$base/lmm/status" | jq .config_schema.newer)" = true ]'
put /lmm/settings '{"ui":{"theme":"light"}}' >/dev/null
check "newer: chat still works" chat
stop
check "newer: unknown fields and version kept on save" 'jq -e ".schema_version == 99 and .from_the_future.keep and .ui.theme == \"light\"" "$cfg/settings.json" >/dev/null'

echo "Upgrade smoke passed ($old_tag -> current -> $old_tag)"
