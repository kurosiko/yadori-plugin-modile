#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
HOSTS=()
HOSTS_CSV=()
USE_MANIFEST_HOSTS=0
MODILE_TOML=""
USE_MODILE_TOML=0
KEY_PATH=""
ALLOW_UNSIGNED=0
OUT_PATH=""
WASM_PATH=""
YADORI_CLI="yadori"
BUILDER="${YADORI_CARGO_BUILDER:-cargo}"
SKIP_BUILD=0

usage() {
  cat <<'EOF'
Usage: scripts/pack.sh [options] (--key <signing.key> | --allow-unsigned) --out <modile.yadori>

Options:
  --host <hostname>            Allowed HTTPS host (repeatable, supports leading '*.').
  --hosts-csv <csv>            Comma/newline-separated allowed HTTPS hosts (repeatable).
  --use-manifest-hosts         Keep permissions.network from manifest.json when no host override is given.
  --from-modile-toml [path]    Extract distinct HTTPS hosts from modile.toml (never printed).
                               Defaults to ~/.config/modile/modile.toml when path is omitted.
  --key <path>                 Ed25519 signing key created by `yadori keygen`.
  --allow-unsigned             Allow omitting --key (dev/dry-run only; cannot be installed without dev mode).
  --out <path>                 Output .yadori package path.
  --wasm <path>                Use an explicit prebuilt .wasm binary (implies --skip-build).
  --yadori-cli <bin>           Path to yadori CLI binary (default: yadori).
  --builder <bin>              Cargo-compatible builder binary (default: $YADORI_CARGO_BUILDER or cargo).
  --skip-build                 Reuse ${CARGO_TARGET_DIR:-target}/wasm32-wasip2/release/modile.wasm.
EOF
}

while (( $# > 0 )); do
  case "$1" in
    --host)
      HOSTS+=("${2:-}")
      shift 2
      ;;
    --hosts-csv)
      HOSTS_CSV+=("${2:-}")
      shift 2
      ;;
    --use-manifest-hosts)
      USE_MANIFEST_HOSTS=1
      shift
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
    --allow-unsigned)
      ALLOW_UNSIGNED=1
      shift
      ;;
    --out)
      OUT_PATH="${2:-}"
      shift 2
      ;;
    --wasm)
      WASM_PATH="${2:-}"
      SKIP_BUILD=1
      shift 2
      ;;
    --yadori-cli)
      YADORI_CLI="${2:-}"
      shift 2
      ;;
    --builder)
      BUILDER="${2:-}"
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

if [[ -z "$OUT_PATH" ]]; then
  echo "--out is required." >&2
  usage >&2
  exit 2
fi
if [[ -z "$KEY_PATH" && "$ALLOW_UNSIGNED" -eq 0 ]]; then
  echo "--key is required (or pass --allow-unsigned for dev/dry-run only)." >&2
  usage >&2
  exit 2
fi
if (( ${#HOSTS[@]} == 0 )) && (( ${#HOSTS_CSV[@]} == 0 )) && [[ "$USE_MODILE_TOML" -eq 0 && "$USE_MANIFEST_HOSTS" -eq 0 ]]; then
  echo "Specify at least one --host, --hosts-csv, --from-modile-toml, or --use-manifest-hosts." >&2
  usage >&2
  exit 2
fi

if [[ "$SKIP_BUILD" -eq 0 ]]; then
  if ! command -v "$BUILDER" >/dev/null 2>&1; then
    echo "Builder binary not found: $BUILDER" >&2
    exit 1
  fi
  "$BUILDER" build --manifest-path "$ROOT/Cargo.toml" --locked --release --target wasm32-wasip2
fi

if [[ -n "$WASM_PATH" ]]; then
  WASM="$WASM_PATH"
else
  WASM="${CARGO_TARGET_DIR:-$ROOT/target}/wasm32-wasip2/release/modile.wasm"
fi
if [[ ! -f "$WASM" ]]; then
  echo "Missing WASM binary: $WASM" >&2
  exit 1
fi

TMP="$(mktemp -d "${TMPDIR:-/tmp}/yadori-modile-pack.XXXXXX")"
chmod 700 "$TMP"
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$TMP/src"

HOSTS_CSV_JOINED=""
if (( ${#HOSTS_CSV[@]} > 0 )); then
  HOSTS_CSV_JOINED="$(printf '%s\n' "${HOSTS_CSV[@]}")"
fi

python3 - "$ROOT" "$TMP/src" "$MODILE_TOML" "$USE_MANIFEST_HOSTS" "$HOSTS_CSV_JOINED" "${HOSTS[@]}" <<'PY'
import json, re, shutil, sys, tomllib, urllib.parse
from pathlib import Path

root = Path(sys.argv[1])
out_dir = Path(sys.argv[2])
toml_path_str = sys.argv[3]
use_manifest_hosts = sys.argv[4] == "1"
hosts_csv_raw = sys.argv[5]
cli_hosts = sys.argv[6:]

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

for part in re.split(r"[,\r\n]+", hosts_csv_raw):
    item = part.strip()
    if item:
        add_host(item, 443)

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

manifest = json.loads((root / "manifest.json").read_text(encoding="utf-8"))
if rules:
    manifest["permissions"]["network"] = rules
elif use_manifest_hosts:
    existing = manifest.get("permissions", {}).get("network") or []
    if not existing:
        raise SystemExit("manifest.json permissions.network is empty.")
    rules = existing
else:
    raise SystemExit("No valid HTTPS hosts resolved for permissions.network.")

(out_dir / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
shutil.copyfile(root / "README.md", out_dir / "README.md")
print(f"network_rules={len(rules)}")
PY

mkdir -p "$(dirname "$OUT_PATH")"
PACK_ARGS=(plugin pack "$TMP/src" --wasm "$WASM" --out "$OUT_PATH")
INSPECT_ARGS=(plugin inspect)
EXPECT_SIGNED=0
if [[ -n "$KEY_PATH" ]]; then
  PACK_ARGS+=(--key "$KEY_PATH")
  EXPECT_SIGNED=1
else
  INSPECT_ARGS+=(--allow-unsigned)
fi
INSPECT_ARGS+=("$OUT_PATH")

"$YADORI_CLI" "${PACK_ARGS[@]}"

"$YADORI_CLI" "${INSPECT_ARGS[@]}" > "$TMP/inspect.json"
python3 - "$EXPECT_SIGNED" "$TMP/inspect.json" <<'PY'
import json, sys
from pathlib import Path
expect_signed = sys.argv[1] == "1"
data = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8"))
pid = data["id"]
ver = data["version"]
ntools = len(data["tools"])
warnings = data.get("warnings", [])
signed = bool(data.get("publisher_fingerprint"))
if (expect_signed and not signed) or warnings:
    types = [w.split("(")[0].split("{")[0].strip() for w in warnings]
    raise SystemExit(f"inspect failed: signed={signed} expect_signed={expect_signed} warnings={types}")
print(f"inspect_ok id={pid} version={ver} tools={ntools} warnings=0 signed={signed}")
PY
