#!/usr/bin/env bash
# Runs modeld against a fake engine and a tiny GGUF in a throw-away config
# directory, so the load / chat / unload flow can be tried without real models.
#
#   tools/smoke/run.sh            # starts modeld on port 11599 (Ctrl-C to stop)
#   curl -s localhost:11599/lmm/models | jq .
#   curl -s -X POST -H 'Content-Type: application/json' -d '{}' localhost:11599/lmm/models/tiny-test-q4_k_m/load
#   curl -s localhost:11599/v1/chat/completions -H 'Content-Type: application/json' \
#        -d '{"model":"tiny-test-q4_k_m","messages":[{"role":"user","content":"hi"}]}'
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
cfg="$(mktemp -d)"
trap 'rm -rf "$cfg"' EXIT
mkdir -p "$cfg/engines" "$cfg/models"
cp "$here/fake.toml" "$cfg/engines/"
cp "$here/tiny-test-Q4_K_M.gguf" "$cfg/models/"
chmod +x "$here/fake-engine"
cat > "$cfg/config.toml" <<TOML
gateway_port = ${PORT:-11599}
model_dirs = ["$cfg/models"]
probe_ports = []
open_webui_db = "$cfg/missing.db"
cindy_db = "$cfg/missing-cindy.db"
[engine_paths]
fake = "$here/fake-engine"
TOML
echo "config dir: $cfg"
cd "$repo"
LMM_CONFIG_DIR="$cfg" cargo run -q -p modeld
