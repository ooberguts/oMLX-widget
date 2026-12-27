#!/bin/zsh
# Install, update, share and control the oMLX engine. Used by oMLX Widget.
#
#   engine.sh status | check | install [tag] | start | stop | restart
#   engine.sh share status|on|off|newkey
#
# stdout carries JSON lines only; the last one is the result. Everything else
# goes to stderr. AI_ROOT defaults to ~/AI.
#
# For tests: OMLX_PORT, OMLX_LABEL, OMLX_AGENT_DIR, OMLX_NO_LAUNCHD=1,
# OMLX_DMG (local disk image), OMLX_RELEASES_JSON (local release list),
# OMLX_OS_VERSION, OMLX_HEALTH_TIMEOUT, OMLX_TEST_FAIL_HEALTH=1.
# Code signature checks apply to every disk image, local ones included.
set -u
setopt pipefail no_nomatch

exec 3>&1 1>&2

SELF_DIR="${${(%):-%x}:A:h}"
AI_ROOT="${AI_ROOT:-$HOME/AI}"
AI_ROOT="${AI_ROOT:a}"
OMLX_DIR="$AI_ROOT/omlx"
DATA="$OMLX_DIR/data"
APP="$OMLX_DIR/oMLX.app"
VENV="$OMLX_DIR/.venv"
CTL="$OMLX_DIR/bin/omlxctl"
LABEL="${OMLX_LABEL:-ai.omlx.server}"
PLIST="${OMLX_AGENT_DIR:-$HOME/Library/LaunchAgents}/$LABEL.plist"
# Older installs had the port written into omlxctl itself.
legacy_port() {
  sed -n 's/^PORT="\${OMLX_PORT:-\([0-9]*\)}"$/\1/p' "$CTL" 2>/dev/null | head -1
}
PORT="${OMLX_PORT:-$(cat "$DATA/port" 2>/dev/null)}"
PORT="${PORT:-$(legacy_port)}"
PORT="${PORT:-8000}"
TEAM_ID="PSK5Q5T46L"
API="https://api.github.com/repos/jundot/omlx/releases"
LOCK="$OMLX_DIR/.engine.lock"
STAGING="$OMLX_DIR/.staging"

WORK=""
MOUNT=""
LOCKED=0

# ── output ───────────────────────────────────────────────────────────────────
json_str() {
  local s="$1"
  s="${s//\\/\\\\}"
  s="${s//\"/\\\"}"
  s="${s//[[:cntrl:]]/ }"
  print -rn -- "\"$s\""
}
emit() { print -r -u3 -- "$1"; }
fail() { emit "{\"ok\":false,\"error\":$(json_str "$1")}"; exit 1; }
step() {
  if [[ -n "${2:-}" ]]; then emit "{\"step\":\"$1\",\"progress\":$2}"
  else emit "{\"step\":\"$1\"}"; fi
}

cleanup() {
  [[ -n "$MOUNT" ]] && hdiutil detach "$MOUNT" -quiet 2>/dev/null
  [[ -n "$WORK" ]] && rm -rf "$WORK"
  [[ "$LOCKED" == 1 ]] && { rm -rf "$STAGING"; rm -rf "$LOCK"; }
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

lock() {
  mkdir -p "$OMLX_DIR" || fail "Cannot create $OMLX_DIR."
  if ! mkdir "$LOCK" 2>/dev/null; then
    local owner
    owner="$(cat "$LOCK/pid" 2>/dev/null)"
    if [[ "$owner" == <-> ]] && kill -0 "$owner" 2>/dev/null; then
      fail "Another engine operation is already running."
    fi
    rm -rf "$LOCK"
    mkdir "$LOCK" 2>/dev/null || fail "Cannot create the lock at $LOCK."
  fi
  print -r -- $$ >"$LOCK/pid"
  LOCKED=1
  # An update interrupted between its two renames leaves only the old engine.
  [[ ! -e "$APP" && -d "$APP.old" ]] && mv "$APP.old" "$APP"
}

# ── engine facts ─────────────────────────────────────────────────────────────
engine_kind() {
  if [[ -x "$APP/Contents/MacOS/omlx-cli" ]]; then print app
  elif [[ -x "$VENV/bin/omlx" ]]; then print venv
  else print none; fi
}

engine_version() {
  case "$(engine_kind)" in
    app)  plutil -extract CFBundleShortVersionString raw "$APP/Contents/Info.plist" 2>/dev/null ;;
    venv) "$VENV/bin/omlx" --version 2>/dev/null | tail -1 | awk '{print $NF}' ;;
  esac
}

health_code() {
  curl -s -o /dev/null -w '%{http_code}' --max-time 2 "http://127.0.0.1:$PORT/health" 2>/dev/null
}
is_up() { local c="$(health_code)"; [[ "$c" == 200 || "$c" == 503 ]]; }
port_taken() { lsof -nP -iTCP:"$PORT" -sTCP:LISTEN >/dev/null 2>&1; }

status_fields() {
  local running=false
  is_up && running=true
  print -rn -- "\"ok\":true,\"kind\":\"$(engine_kind)\",\"version\":$(json_str "$(engine_version)"),\"running\":$running"
}

# Run the engine's own Python (macOS ships none without developer tools).
engine_python() {
  case "$(engine_kind)" in
    app)
      local res="$APP/Contents/Resources"
      local py="$res/Python/cpython-3.11"
      PYTHONHOME="$py" PYTHONDONTWRITEBYTECODE=1 PYTHONNOUSERSITE=1 \
      PYTHONPATH="$res:$res/Python/framework-mlx-base/lib/python3.11/site-packages" \
        "$py/bin/python3" "$@" ;;
    venv) PYTHONDONTWRITEBYTECODE=1 "$VENV/bin/python" "$@" ;;
    *) return 127 ;;
  esac
}

edit_settings() {
  local err
  err="$(engine_python "$SELF_DIR/settings.py" "$1" "$DATA/settings.json" 2>&1)" \
    || fail "${${(f)err}[-1]:-Could not update settings.json.}"
}

write_host() {
  mkdir -p "$DATA"
  print -r -- "$1" >"$DATA/host.tmp" && mv -f "$DATA/host.tmp" "$DATA/host" \
    || fail "Could not save the listen address."
}

is_shared() { [[ "$(cat "$DATA/host" 2>/dev/null)" == "0.0.0.0" ]]; }

# ── service ──────────────────────────────────────────────────────────────────
# One label per machine: never take over another install's LaunchAgent.
check_agent() {
  [[ "${OMLX_NO_LAUNCHD:-0}" == 1 || ! -f "$PLIST" ]] && return 0
  local other
  other="$(plutil -extract ProgramArguments.0 raw "$PLIST" 2>/dev/null)"
  [[ "$other" -ef "$CTL" || "$other" == "$CTL" ]] \
    || fail "Another oMLX install already owns the $LABEL service (${other:-unknown}). Remove $PLIST first."
}

write_agent() {
  [[ "${OMLX_NO_LAUNCHD:-0}" == 1 || -f "$PLIST" ]] && return 0
  mkdir -p "${PLIST:h}" "$AI_ROOT/logs"
  local tmp="$PLIST.tmp"
  rm -f "$tmp"
  plutil -create xml1 "$tmp" \
    && plutil -insert Label -string "$LABEL" "$tmp" \
    && plutil -insert ProgramArguments -array "$tmp" \
    && plutil -insert ProgramArguments.0 -string "$CTL" "$tmp" \
    && plutil -insert ProgramArguments.1 -string serve "$tmp" \
    && plutil -insert RunAtLoad -bool true "$tmp" \
    && plutil -insert KeepAlive -dictionary "$tmp" \
    && plutil -insert KeepAlive.SuccessfulExit -bool false "$tmp" \
    && plutil -insert StandardOutPath -string "$AI_ROOT/logs/omlx.out.log" "$tmp" \
    && plutil -insert StandardErrorPath -string "$AI_ROOT/logs/omlx.err.log" "$tmp" \
    && plutil -insert WorkingDirectory -string "$AI_ROOT" "$tmp" \
    && plutil -insert ProcessType -string Interactive "$tmp" \
    && mv -f "$tmp" "$PLIST" \
    || fail "Could not write the LaunchAgent at $PLIST."
}

# Install the bundled omlxctl, preserving a custom port from an older one.
sync_ctl() {
  mkdir -p "$OMLX_DIR/bin" "$DATA" "$AI_ROOT/models" "$AI_ROOT/logs" "$AI_ROOT/cache/kv"
  if [[ -f "$CTL" ]] && ! cmp -s "$SELF_DIR/omlxctl" "$CTL"; then
    local old
    old="$(legacy_port)"
    [[ -n "$old" && "$old" != 8000 && ! -f "$DATA/port" ]] && print -r -- "$old" >"$DATA/port"
    cp -p "$CTL" "$CTL.bak"
  fi
  [[ -n "${OMLX_PORT:-}" ]] && print -r -- "$OMLX_PORT" >"$DATA/port"
  cp "$SELF_DIR/omlxctl" "$CTL.tmp" && chmod 755 "$CTL.tmp" && mv -f "$CTL.tmp" "$CTL" \
    || fail "Could not write $CTL."
}

prepare_service() { check_agent; sync_ctl; write_agent; }

stop_server() {
  [[ -x "$CTL" ]] || return 0
  "$CTL" stop >/dev/null
}

require_free_port() {
  local i
  for i in {1..25}; do
    port_taken || return 0
    sleep 0.2
  done
  fail "Something else is already using port $PORT. Quit it (for example the oMLX menu bar app) and try again."
}

# Start the server and wait until our own process answers /health.
start_and_wait() {
  "$CTL" start >/dev/null 3>&- || return 1   # the server must not hold our stdout
  local limit="${OMLX_HEALTH_TIMEOUT:-120}" seen=0 pid code
  local began=$SECONDS
  while (( SECONDS - began < limit )); do
    pid="$(head -1 "$DATA/server.pid" 2>/dev/null)"
    if [[ "$pid" == <-> ]] && kill -0 "$pid" 2>/dev/null; then
      seen=1
      code="$(health_code)"
      [[ "$code" == 200 ]] && return 0
      # Loading pinned models can take minutes.
      [[ "$code" == 503 ]] && limit=600
    elif (( seen )) || (( SECONDS - began > 20 )); then
      return 1
    fi
    sleep 0.5
  done
  return 1
}

health_error() {
  print -r -- "The server did not start. See $AI_ROOT/logs/omlx.err.log and $DATA/logs/server.log."
}

require_engine() {
  [[ "$(engine_kind)" != none ]] || fail "No oMLX engine is installed yet."
}

# ── releases ─────────────────────────────────────────────────────────────────
field() { plutil -extract "$1" raw -o - "$2" 2>/dev/null; }

fetch_releases() {
  WORK="${WORK:-$(mktemp -d "${TMPDIR:-/tmp}/omlx-engine.XXXXXX")}"
  if [[ -n "${OMLX_RELEASES_JSON:-}" ]]; then
    cp "$OMLX_RELEASES_JSON" "$WORK/releases.json" || fail "Cannot read OMLX_RELEASES_JSON."
  else
    curl -fsSL --proto '=https' --max-time 30 -H 'Accept: application/vnd.github+json' \
      -o "$WORK/releases.json" "$API?per_page=30" \
      || fail "Could not reach GitHub to look up oMLX releases. Check your connection and try again."
  fi
  [[ -n "$(field 0.tag_name "$WORK/releases.json")" ]] || fail "GitHub returned no oMLX releases."
}

# Sets REL to the index of the wanted release: the tag given, or the highest
# stable version. A second argument requires an asset ending with that text.
pick_release() {
  local want="$1" suffix="${2:-}" json="$WORK/releases.json" i=0 tag
  local -a tags
  typeset -A index
  while tag="$(field $i.tag_name "$json")"; do
    if [[ -n "$want" ]]; then
      [[ "$tag" == "$want" ]] && { REL=$i; return 0; }
    elif [[ "$(field $i.draft "$json")" != true && "$(field $i.prerelease "$json")" != true ]] \
         && print -r -- "$tag" | grep -Eq '^v?[0-9]+(\.[0-9]+)*([.-]?post[0-9]+)?$' \
         && { [[ -z "$suffix" ]] || find_asset $i "$suffix"; }; then
      tags+=("${tag#v}")
      index[${tag#v}]=$i
    fi
    (( i++ ))
  done
  [[ -z "$want" && ${#tags} -gt 0 ]] || return 1
  tags=("${(@On)tags}")
  REL=${index[$tags[1]]}
}

# find_asset <release index> <name suffix>: sets ASSET_URL, _DIGEST and _SIZE.
find_asset() {
  local json="$WORK/releases.json" j=0 name
  while name="$(field $1.assets.$j.name "$json")"; do
    if [[ "$name" == *"$2" ]]; then
      ASSET_URL="$(field $1.assets.$j.browser_download_url "$json")"
      ASSET_DIGEST="$(field $1.assets.$j.digest "$json")" || ASSET_DIGEST=""
      ASSET_SIZE="$(field $1.assets.$j.size "$json")" || ASSET_SIZE=0
      return 0
    fi
    (( j++ ))
  done
  return 1
}

# is_newer <latest> <installed>
is_newer() {
  local latest="${1#v}" have="${2#v}"
  [[ -n "$have" ]] || return 0
  [[ "$latest" != "$have" ]] || return 1
  # A dev or rc build is older than the release with the same number.
  local base="${have%%.(dev|rc|a|b)<->*}"
  base="${base%%(rc|a|b)<->*}"
  [[ "$latest" == "$base" ]] && return 0
  local -a pair
  pair=("$latest" "$base")
  pair=("${(@On)pair}")
  [[ "$pair[1]" == "$latest" ]]
}

# ── install ──────────────────────────────────────────────────────────────────
asset_suffix() {
  local os="${OMLX_OS_VERSION:-$(sw_vers -productVersion)}"
  case "${os%%.*}" in
    15)    print -r -- "-macos15-sequoia.dmg" ;;
    26|27) print -r -- "-macos26-27.dmg" ;;
    *) return 1 ;;
  esac
}

download_engine() {
  local tag="$1" suffix="$2"
  step checking
  fetch_releases
  if ! pick_release "$tag" "$suffix"; then
    [[ -n "$tag" ]] && fail "There is no oMLX release called $tag."
    fail "No stable oMLX release has a download for this version of macOS."
  fi
  find_asset $REL "$suffix" || fail "That oMLX release has no download for this version of macOS."
  [[ "$ASSET_DIGEST" == sha256:* ]] \
    || fail "GitHub lists no checksum for this download, so it cannot be verified."

  local free
  free="$(df -k "$OMLX_DIR" | awk 'NR==2{print $4}')"
  (( free > 3 * 1024 * 1024 )) || fail "Not enough disk space: installing the engine needs about 3 GB free."

  DMG="$WORK/omlx.dmg"
  local proto='=https'
  [[ -n "${OMLX_RELEASES_JSON:-}" ]] && proto='=https,file'
  step downloading 0
  curl -fsSL --proto "$proto" --proto-redir '=https' --retry 3 -o "$DMG" "$ASSET_URL" &
  local job=$! have last="" pct
  while kill -0 $job 2>/dev/null; do
    sleep 0.5
    have="$(stat -f %z "$DMG" 2>/dev/null || print 0)"
    if (( ASSET_SIZE > 0 )); then
      pct="$(printf '%.2f' $(( have * 1.0 / ASSET_SIZE )))"
      [[ "$pct" != "$last" ]] && step downloading "$pct"
      last="$pct"
    fi
  done
  wait $job || fail "The download failed. Check your connection and try again."

  step verifying
  local sum
  sum="$(shasum -a 256 "$DMG" | awk '{print $1}')"
  [[ "sha256:$sum" == "$ASSET_DIGEST" ]] \
    || fail "The download does not match its published checksum, so it was discarded."
}

# Where an already attached disk image is mounted, if it is.
mounted_at() {
  local info="$WORK/info.plist" i=0 j image mp
  hdiutil info -plist >"$info" 2>/dev/null || return 1
  while image="$(field images.$i.image-path "$info")"; do
    if [[ "$image" -ef "$1" ]]; then
      for j in {0..15}; do
        mp="$(field images.$i.system-entities.$j.mount-point "$info")" || continue
        print -r -- "$mp"
        return 0
      done
    fi
    (( i++ ))
  done
  return 1
}

# Copy oMLX.app out of the image into the staging folder and check its signature.
stage_engine() {
  step installing
  WORK="${WORK:-$(mktemp -d "${TMPDIR:-/tmp}/omlx-engine.XXXXXX")}"
  local want="$WORK/mnt" at="" i mp
  mkdir -p "$want"
  if hdiutil attach "$DMG" -nobrowse -readonly -noautoopen -plist -mountpoint "$want" >"$WORK/attach.plist"; then
    for i in {0..15}; do
      mp="$(field system-entities.$i.mount-point "$WORK/attach.plist")" || continue
      [[ -n "$mp" ]] && at="$mp"
    done
    [[ -n "$at" ]] || at="$want"
  else
    at="$(mounted_at "$DMG")"
    [[ -n "$at" ]] || fail "Could not open the disk image."
  fi
  # An image that was already open keeps its mount point; leave that one mounted.
  [[ "$at" -ef "$want" ]] && MOUNT="$want"
  [[ -d "$at/oMLX.app" ]] || fail "The disk image does not contain oMLX.app."

  rm -rf "$STAGING"
  mkdir -p "$STAGING"
  ditto "$at/oMLX.app" "$STAGING/oMLX.app" || fail "Could not copy the engine. Is the disk full?"

  step verifying
  local app="$STAGING/oMLX.app" info
  codesign --verify --deep --strict "$app" \
    || fail "The engine's code signature is invalid, so it was not installed."
  info="$(codesign -dv --verbose=4 "$app" 2>&1)"
  print -r -- "$info" | grep -qx "TeamIdentifier=$TEAM_ID" \
    || fail "The engine is not signed by the oMLX developer, so it was not installed."
  spctl -a -t exec "$app" \
    || fail "macOS Gatekeeper rejected the engine, so it was not installed."
  [[ -x "$app/Contents/MacOS/omlx-cli" ]] || fail "The engine has no command line tool."
}

cmd_install() {
  local tag="${1:-}" suffix
  [[ "$(uname -s)" == Darwin && "$(sysctl -n hw.optional.arm64 2>/dev/null)" == 1 ]] \
    || fail "oMLX needs a Mac with Apple Silicon."
  suffix="$(asset_suffix)" \
    || fail "oMLX needs macOS 15, 26 or 27; this Mac runs ${OMLX_OS_VERSION:-$(sw_vers -productVersion)}."
  lock
  check_agent

  if [[ -n "${OMLX_DMG:-}" ]]; then
    [[ -f "$OMLX_DMG" ]] || fail "OMLX_DMG does not point to a file."
    DMG="${OMLX_DMG:A}"
  else
    download_engine "$tag" "$suffix"
  fi
  stage_engine

  step starting
  local had_app=0 was_up=0
  [[ -d "$APP" ]] && had_app=1
  is_up && was_up=1
  prepare_service
  stop_server
  require_free_port

  # Keep what a failed update needs to restore.
  [[ -f "$DATA/settings.json" ]] && cp -p "$DATA/settings.json" "$DATA/settings.json.pre-update"
  rm -rf "$APP.old"
  (( had_app )) && { mv "$APP" "$APP.old" || fail "Could not move the old engine aside."; }
  if ! mv "$STAGING/oMLX.app" "$APP"; then
    (( had_app )) && mv "$APP.old" "$APP"
    fail "Could not put the new engine in place."
  fi

  local ok=1 op=prepare err=""
  is_shared && op=share-on
  err="$(engine_python "$SELF_DIR/settings.py" $op "$DATA/settings.json" 2>&1)" || ok=0
  if (( ok )); then
    start_and_wait || ok=0
    [[ "${OMLX_TEST_FAIL_HEALTH:-0}" == 1 ]] && ok=0
  fi

  if (( ! ok )); then
    local why="${${(f)err}[-1]:-$(health_error)}"
    stop_server
    rm -rf "$APP"
    [[ -f "$DATA/settings.json.pre-update" ]] && mv -f "$DATA/settings.json.pre-update" "$DATA/settings.json"
    if (( had_app )); then
      mv "$APP.old" "$APP" || fail "The new engine failed and the old one is left at $APP.old."
    fi
    if (( was_up )) && [[ "$(engine_kind)" != none ]]; then
      start_and_wait || fail "The new engine failed, and the previous one did not restart. $why"
    fi
    (( had_app )) && fail "The new engine failed to start, so the previous one was restored. $why"
    fail "The engine was not installed. $why"
  fi

  rm -rf "$APP.old" "$DATA/settings.json.pre-update"
  emit "{$(status_fields)}"
}

# ── sharing ──────────────────────────────────────────────────────────────────
client_key() {
  local i=0 name
  while name="$(plutil -extract auth.sub_keys.$i.name raw "$DATA/settings.json" 2>/dev/null)"; do
    [[ "$name" == widget-clients ]] && {
      plutil -extract auth.sub_keys.$i.key raw "$DATA/settings.json" 2>/dev/null
      return
    }
    (( i++ ))
  done
}

share_status() {
  local name enabled=false pairing="" key
  name="$(scutil --get LocalHostName 2>/dev/null)" || name="$(hostname -s)"
  if is_shared; then
    enabled=true
    key="$(client_key)"
    [[ -n "$key" ]] && pairing=",\"pairing\":$(json_str "omlx://$name.local:$PORT#$key")"
  fi
  emit "{\"ok\":true,\"enabled\":$enabled,\"url\":$(json_str "http://$name.local:$PORT/v1")$pairing}"
}

cmd_share() {
  local action="${1:-status}"
  case "$action" in
    status) share_status; return ;;
    on|off|newkey) ;;
    *) fail "usage: engine.sh share status|on|off|newkey" ;;
  esac
  require_engine
  lock
  # The server rewrites its settings, so edit them only while it is down.
  prepare_service
  stop_server
  require_free_port
  case "$action" in
    on)     edit_settings share-on; write_host 0.0.0.0 ;;
    off)    write_host 127.0.0.1 ;;
    newkey) edit_settings newkey ;;
  esac
  if ! start_and_wait; then
    if [[ "$action" == on ]]; then
      stop_server
      write_host 127.0.0.1
      start_and_wait
      fail "Sharing was left off. $(health_error)"
    fi
    fail "$(health_error)"
  fi
  share_status
}

# ── commands ─────────────────────────────────────────────────────────────────
case "${1:-}" in
  status)
    emit "{$(status_fields)}" ;;
  check)
    fetch_releases
    pick_release "" || fail "No stable oMLX release was found."
    latest="$(field $REL.tag_name "$WORK/releases.json")"
    available=false
    is_newer "$latest" "$(engine_version)" && available=true
    emit "{$(status_fields),\"latest\":$(json_str "$latest"),\"available\":$available}" ;;
  install)
    cmd_install "${2:-}" ;;
  share)
    cmd_share "${2:-status}" ;;
  start|restart)
    require_engine
    lock
    prepare_service
    # Settings are only touched while the server is down.
    if [[ "$1" == restart ]] || ! is_up; then
      stop_server
      require_free_port
      if is_shared; then edit_settings share-on; fi
      start_and_wait || fail "$(health_error)"
    fi
    emit "{$(status_fields)}" ;;
  stop)
    lock
    check_agent
    [[ -x "$CTL" ]] && sync_ctl
    stop_server
    emit "{$(status_fields)}" ;;
  *)
    fail "usage: engine.sh status|check|install [tag]|share status|on|off|newkey|start|stop|restart" ;;
esac
