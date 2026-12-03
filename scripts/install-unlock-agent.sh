#!/usr/bin/env bash
# Install the "Unlock Agent": a Hermes profile that runs a local, uncensored
# (abliterated) model through Ollama. No Claude account, no cloud fallback:
# prompts and answers never leave the machine.
#
# After this, AGK-TUI's New session menu (n → "Unlock Agent") and the
# `unlock-agent` command both open it.
#
# Usage: scripts/install-unlock-agent.sh [--pull]
#   --pull   download the model(s) first (about 17 GB each) when missing
#
# Override with AGK_UNLOCK_MODEL (the abliterated GGUF) and
# AGK_UNLOCK_TEMPLATE (an Ollama model whose chat template supports tools).
set -euo pipefail

MODEL="${AGK_UNLOCK_MODEL:-hf.co/OBLITERATUS/Qwen3.8-27B-OBLITERATED:Q4_K_M}"
TEMPLATE="${AGK_UNLOCK_TEMPLATE:-qwen3.8:27b}"
ALIAS="qwen-unlocked"
PROFILE="unlock-agent"
HERMES_HOME="${HERMES_HOME:-$HOME/.hermes}"
PROFILE_DIR="$HERMES_HOME/profiles/$PROFILE"
BIN_DIR="${AGK_BIN_DIR:-$HOME/.local/bin}"
PULL=0

for argument in "$@"; do
  case "$argument" in
    --pull) PULL=1 ;;
    -h|--help) sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown option: $argument" >&2; exit 2 ;;
  esac
done

need() { command -v "$1" >/dev/null 2>&1 || { echo "$1 is required: $2" >&2; exit 1; }; }
need ollama "install it from https://ollama.com"
need hermes "install AGK-TUI first (it installs Hermes)"
HERMES="$(command -v hermes)"

have_model() { ollama show "$1" >/dev/null 2>&1; }

if ! have_model "$MODEL"; then
  if [ "$PULL" = 1 ]; then
    ollama pull "$MODEL"
  else
    echo "Model $MODEL is not pulled. Run: ollama pull $MODEL  (or rerun with --pull)" >&2
    exit 1
  fi
fi

# The abliterated GGUF ships a chat template without tool calls, and Hermes
# needs tools. Rebuild the alias on the template of the stock model it was
# derived from; the weights are shared, so this costs no extra disk.
if ! have_model "$TEMPLATE" && [ "$PULL" = 1 ]; then
  ollama pull "$TEMPLATE"
fi
if have_model "$TEMPLATE"; then
  work="$(mktemp -d)"
  trap 'rm -rf "$work"' EXIT
  { echo "FROM $MODEL"; ollama show --modelfile "$TEMPLATE" | grep -v '^FROM '; } > "$work/Modelfile"
  ollama rm "$ALIAS" >/dev/null 2>&1 || true
  ollama create "$ALIAS" -f "$work/Modelfile" >/dev/null 2>&1
  echo "Model alias $ALIAS: $MODEL with the $TEMPLATE chat template (tools enabled)"
else
  ollama cp "$MODEL" "$ALIAS" >/dev/null 2>&1
  echo "Warning: $TEMPLATE is not pulled, so $ALIAS keeps the GGUF template and" >&2
  echo "Hermes tools will not work. Pull it and rerun: ollama pull $TEMPLATE" >&2
fi

if ! "$HERMES" profile list 2>/dev/null | grep -qw "$PROFILE"; then
  "$HERMES" profile create "$PROFILE" --no-credentials \
    --description "Local uncensored model ($ALIAS) via Ollama. No Claude account, no cloud."
fi

mkdir -p "$PROFILE_DIR"
[ -f "$PROFILE_DIR/config.yaml" ] && cp "$PROFILE_DIR/config.yaml" "$PROFILE_DIR/config.yaml.bak-$(date +%Y%m%dT%H%M%S)"
cat > "$PROFILE_DIR/config.yaml" <<YAML
# unlock-agent: local abliterated model ONLY. No hosted provider, no cloud fallback.
model:
  default: $ALIAS
  provider: ollama-local
_config_version: 54
fallback_providers: []
providers:
  ollama-local:
    name: Ollama local (unlocked)
    api: http://127.0.0.1:11434/v1
    transport: chat_completions
    default_model: $ALIAS
    discover_models: false
    models:
      $ALIAS:
        context_length: 65536
auxiliary:
  free_only: true
telemetry:
  shared_metrics:
    enabled: false
    send: false
    offer_version: 2
YAML

[ -f "$PROFILE_DIR/SOUL.md" ] || cat > "$PROFILE_DIR/SOUL.md" <<'MD'
# unlock-agent
You run on a local, uncensored model through Ollama on this machine. Nothing leaves the machine.
Answer the owner directly and completely.
MD

mkdir -p "$BIN_DIR"
printf '#!/bin/sh\nexec "%s" -p %s "$@"\n' "$HERMES" "$PROFILE" > "$BIN_DIR/unlock-agent"
chmod +x "$BIN_DIR/unlock-agent"

echo "Installed. Open it from AGK-TUI (n → Unlock Agent), or run:"
echo "  unlock-agent chat -q \"hello\" --oneshot"
