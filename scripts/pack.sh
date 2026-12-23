#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
HOSTS=()
MODILE_TOML=""
USE_MODILE_TOML=0
KEY_PATH=""
OUT_PATH=""
YADORI_CLI="yadori"
SKIP_BUILD=0

usage() {
  cat <<'EOF'
Usage: scripts/pack.sh [options] --key <signing.key> --out <modile.yadori>

Options:
  --host <hostname>            Allowed HTTPS host (repeatable, supports leading '*.').
  --from-modile-toml [path]    Extract distinct HTTPS hosts from modile.toml (never printed).
                               Defaults to ~/.config/modile/modile.toml when path is omitted.
  --key <path>                 Ed25519 signing key created by `yadori keygen`.
  --out <path>                 Output .yadori package path.
  --yadori-cli <bin>           Path to yadori CLI binary (default: yadori).
  --skip-build                 Reuse target/wasm32-wasip2/release/modile.wasm.
EOF
}

while (( $# > 0 )); do
  case "$1" in
    --host)
      HOSTS+=("${2:-}")
      shift 2
      ;;
    --from-modile-toml)
      USE_MODILE_TOML=1
      if (( $# > 1 )) && [[ "$2" != --* ]]; then
        MODILE_TOML="$2"
        shift 2
      else
        MODILE_TOML="${HOME}/.config/modile/modile.toml"
        shift
      fi
      ;;
    --key)
      KEY_PATH="${2:-}"
      shift 2
      ;;
    --out)
      OUT_PATH="${2:-}"
      shift 2
      ;;
    --yadori-cli)
      YADORI_CLI="${2:-}"
      shift 2
      ;;
    --skip-build)
      SKIP_BUILD=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ -z "$KEY_PATH" || -z "$OUT_PATH" ]]; then
  echo "--key and --out are required." >&2
  usage >&2
  exit 2
fi
if (( ${#HOSTS[@]} == 0 )) && [[ "$USE_MODILE_TOML" -eq 0 ]]; then
  echo "Specify at least one --host or --from-modile-toml." >&2
  usage >&2
  exit 2
fi

if [[ "$SKIP_BUILD" -eq 0 ]]; then
  cargo build --manifest-path "$ROOT/Cargo.toml" --locked --release --target wasm32-wasip2
fi

WASM="$ROOT/target/wasm32-wasip2/release/modile.wasm"
if [[ ! -f "$WASM" ]]; then
  echo "Missing WASM binary: $WASM" >&2
  exit 1
fi

TMP="$(mktemp -d "${TMPDIR:-/tmp}/yadori-modile-pack.XXXXXX")"
chmod 700 "$TMP"
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$TMP/src"

python3 - "$ROOT" "$TMP/src" "$MODILE_TOML" "${HOSTS[@]}" <<'PY'
import json, shutil, sys, tomllib, urllib.parse
from pathlib import Path

root = Path(sys.argv[1])
out_dir = Path(sys.argv[2])
toml_path_str = sys.argv[3]
cli_hosts = sys.argv[4:]

rules = []
seen = set()

def add_host(raw_host: str, port: int = 443) -> None:
    host = raw_host.strip().lower()
    if not host or "://" in host or "/" in host or "?" in host or "#" in host or any(c.isspace() for c in host):
        raise SystemExit(f"Invalid hostname supplied (expected bare DNS host or '*.domain'): len={len(host)}")
    key = (host, int(port))
    if key not in seen:
        seen.add(key)
        rules.append({"host": host, "schemes": ["https"], "ports": [int(port)]})

for h in cli_hosts:
    add_host(h, 443)

if toml_path_str:
    cfg_path = Path(toml_path_str)
    with cfg_path.open("rb") as f:
        cfg = tomllib.load(f)
    profiles = cfg.get("profiles", {})
    order = []
    cur = cfg.get("current_profile")
    if isinstance(cur, str) and cur in profiles:
        order.append(cur)
    for name in sorted(profiles.keys()):
        if name not in order:
            order.append(name)
    for name in order:
        pval = profiles.get(name)
        if not isinstance(pval, dict):
            continue
        ep = pval.get("endpoint") or ""
        parsed = urllib.parse.urlparse(ep)
        if parsed.scheme == "https" and parsed.hostname:
            add_host(parsed.hostname, parsed.port or 443)

if not rules:
    raise SystemExit("No valid HTTPS hosts resolved for permissions.network.")

manifest = json.loads((root / "manifest.json").read_text(encoding="utf-8"))
manifest["permissions"]["network"] = rules
(out_dir / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
shutil.copyfile(root / "README.md", out_dir / "README.md")
print(f"network_rules={len(rules)}")
PY

mkdir -p "$(dirname "$OUT_PATH")"
"$YADORI_CLI" plugin pack "$TMP/src" --wasm "$WASM" --key "$KEY_PATH" --out "$OUT_PATH"

"$YADORI_CLI" plugin inspect "$OUT_PATH" | python3 -c '
import json, sys
data = json.load(sys.stdin)
pid = data["id"]
ver = data["version"]
ntools = len(data["tools"])
warnings = data.get("warnings", [])
signed = bool(data.get("publisher_fingerprint"))
if not signed or warnings:
    types = [w.split("(")[0].split("{")[0].strip() for w in warnings]
    raise SystemExit(f"inspect failed: signed={signed} warnings={types}")
print(f"inspect_ok id={pid} version={ver} tools={ntools} warnings=0 signed={signed}")
'
