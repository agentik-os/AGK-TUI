#!/usr/bin/env bash
# Keep AGK session titles current on macOS: a per-user LaunchAgent runs
# `agk autotitle` every 10 minutes. Manual titles are never replaced; auto
# titles are recomputed only when a session's work moved on. Titles come from
# a local Ollama model, so no session content leaves the Mac (unless
# OLLAMA_HOST points at another machine).
#
#   scripts/install-autotitle-agent.sh [--bin-dir DIR] [--interval SECONDS] [--uninstall]
set -euo pipefail

label=com.agentik.agk-autotitle
bin_dir=$HOME/.local/bin
interval=600
uninstall=false
while [ $# -gt 0 ]; do
  case "$1" in
    --bin-dir) bin_dir=${2:?missing directory}; shift 2 ;;
    --interval) interval=${2:?missing seconds}; shift 2 ;;
    --uninstall) uninstall=true; shift ;;
    -h|--help) sed -n '2,9p' "$0"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done
case "$interval" in ''|*[!0-9]*) echo "--interval takes whole seconds" >&2; exit 2 ;; esac
if [ "$(uname -s)" != Darwin ]; then
  echo "LaunchAgents are macOS only; on Linux schedule 'agk autotitle' with a user timer or cron." >&2
  exit 2
fi

plist=$HOME/Library/LaunchAgents/$label.plist
domain=gui/$(id -u)
if [ "$uninstall" = true ]; then
  launchctl bootout "$domain/$label" >/dev/null 2>&1 || true
  rm -f -- "$plist"
  echo "Removed $label"
  exit 0
fi

# Paths go into XML strings: escape &, < and > so any folder name is valid.
# (sed, not ${//}: bash 5.2 expands & in a pattern replacement.)
xml_escape() {
  printf '%s' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g'
}
xml_bin=$(xml_escape "$bin_dir")
xml_home=$(xml_escape "$HOME")

mkdir -p "$HOME/Library/LaunchAgents" "$HOME/Library/Logs"
# Write and check a temporary plist first, so a bad one never replaces (or
# unloads) the agent that is installed.
tmp_plist=$(mktemp "$HOME/Library/LaunchAgents/.$label.XXXXXX")
trap 'rm -f -- "$tmp_plist"' EXIT
cat >"$tmp_plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$label</string>
  <key>ProgramArguments</key>
  <array>
    <string>$xml_bin/agk</string>
    <string>autotitle</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>$xml_bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin</string>
  </dict>
  <key>StartInterval</key><integer>$interval</integer>
  <key>RunAtLoad</key><true/>
  <key>ProcessType</key><string>Background</string>
  <key>LowPriorityIO</key><true/>
  <key>Nice</key><integer>10</integer>
  <key>StandardOutPath</key><string>$xml_home/Library/Logs/agk-autotitle.log</string>
  <key>StandardErrorPath</key><string>$xml_home/Library/Logs/agk-autotitle.log</string>
</dict>
</plist>
EOF
plutil -lint "$tmp_plist" >/dev/null
chmod 644 "$tmp_plist"
launchctl bootout "$domain/$label" >/dev/null 2>&1 || true
mv -f -- "$tmp_plist" "$plist"
trap - EXIT
if launchctl bootstrap "$domain" "$plist" 2>/dev/null; then
  echo "Loaded $label (every ${interval}s, log ~/Library/Logs/agk-autotitle.log)"
else
  echo "Wrote $plist; it loads at the next login (no GUI session to load it into now)." >&2
fi
