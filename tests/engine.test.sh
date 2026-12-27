#!/bin/zsh
# Tests for install.sh, engine.sh and omlxctl. Everything happens in a temporary
# AI_ROOT with its own port and launchd label.
#
#   zsh tests/engine.test.sh                          offline tests (CI)
#   OMLX_DMG=/path/omlx.dmg zsh tests/engine.test.sh  plus a real engine
#
#   OMLX_TEST_PORT=8157     port for the real server
#   OMLX_TEST_NO_LAUNCHD=1  run the real server without launchd
set -u
setopt pipefail

REPO="${0:A:h:h}"
ENGINE="$REPO/Resources/engine.sh"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/omlx-test.XXXXXX")"
TMP="${TMP:A}"

export AI_ROOT="$TMP/AI"
export OMLX_PORT="${OMLX_TEST_PORT:-8157}"
export OMLX_LABEL="ai.omlx.test.$$"
export OMLX_AGENT_DIR="$TMP/agents"
unset OMLX_RELEASES_JSON OMLX_OS_VERSION OMLX_TEST_FAIL_HEALTH OMLX_HEALTH_TIMEOUT
REAL_DMG="${OMLX_DMG:-}"
unset OMLX_DMG
[[ "${OMLX_TEST_NO_LAUNCHD:-0}" == 1 ]] && export OMLX_NO_LAUNCHD=1
[[ "$OMLX_PORT" != 8000 ]] || { print -u2 "refusing to test on port 8000"; exit 2; }

CTL="$AI_ROOT/omlx/bin/omlxctl"
APP="$AI_ROOT/omlx/oMLX.app"
SETTINGS="$AI_ROOT/omlx/data/settings.json"
BASE="http://127.0.0.1:$OMLX_PORT"
PASS=0 FAIL=0

cleanup() {
  [[ -x "$CTL" ]] && "$CTL" stop >/dev/null 2>&1
  rm -rf "$TMP"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

check() {  # check <description> <command...>
  local what="$1"; shift
  if "$@"; then (( PASS++ )); print "ok   - $what"
  else (( FAIL++ )); print "FAIL - $what"; fi
}
equals() { [[ "$1" == "$2" ]] || { print "       expected '$2', got '$1'"; return 1; }; }
has()    { [[ "$1" == *"$2"* ]] || { print "       '$2' not in: $1"; return 1; }; }

# Run engine.sh; leaves the last stdout line in OUT and the exit code in RC.
engine() {
  zsh -f "$ENGINE" "$@" >"$TMP/out" 2>"$TMP/err"
  RC=$?
  OUT="$(tail -1 "$TMP/out")"
}
get() { print -r -- "$OUT" | plutil -extract "$1" raw -o - - 2>/dev/null; }
only_json() {
  local line
  while IFS= read -r line; do [[ "$line" == \{*\} ]] || return 1; done <"$TMP/out"
}

# ── offline ──────────────────────────────────────────────────────────────────
for f in "$ENGINE" "$REPO/Resources/omlxctl" "$REPO/install.sh" "$REPO/build.sh" "$REPO/package.sh"; do
  check "${f:t} parses" zsh -n "$f"
done

engine status
check "status on an empty root" equals "$(get kind)/$(get running)/$RC" "none/false/0"
engine share on
check "share on without an engine fails with a sentence" equals "$(get ok)/$RC" "false/1"
check "stdout is JSON only" only_json
OMLX_OS_VERSION=14.5 engine install
check "unsupported macOS is named" has "$OUT" "this Mac runs 14.5"

# A fixture release list: only v0.8.10 is the newest stable release.
dmg_dir="$TMP/fake" && mkdir -p "$dmg_dir/src/oMLX.app/Contents/MacOS"
print '#!/bin/sh' >"$dmg_dir/src/oMLX.app/Contents/MacOS/omlx-cli"
chmod +x "$dmg_dir/src/oMLX.app/Contents/MacOS/omlx-cli"
plutil -create xml1 "$dmg_dir/src/oMLX.app/Contents/Info.plist"
plutil -insert CFBundleExecutable -string omlx-cli "$dmg_dir/src/oMLX.app/Contents/Info.plist"
plutil -insert CFBundleIdentifier -string test.fake "$dmg_dir/src/oMLX.app/Contents/Info.plist"
codesign --force -s - "$dmg_dir/src/oMLX.app" 2>/dev/null
hdiutil create -quiet -volname fake -srcfolder "$dmg_dir/src" -format UDZO "$dmg_dir/fake.dmg"
good="sha256:$(shasum -a 256 "$dmg_dir/fake.dmg" | awk '{print $1}')"
bad="sha256:$(printf '0%.0s' {1..64})"

release() {  # release <tag> <draft> <prerelease> <digest>
  local assets="" s
  for s in macos15-sequoia macos26-27; do
    assets+="{\"name\":\"oMLX-$1-$s.dmg\",\"browser_download_url\":\"file://$dmg_dir/fake.dmg\",\"digest\":\"$4\",\"size\":1},"
  done
  print -rn -- "{\"tag_name\":\"$1\",\"draft\":$2,\"prerelease\":$3,\"assets\":[${assets%,}]}"
}
releases() {  # releases <digest of the good release>
  local -a r
  r=("$(release v0.9.0.dev1 false false $1)" "$(release v0.9.0rc1 false false $1)"
     "$(release v0.9.9 false true $1)" "$(release v1.0.0 true false $1)"
     "$(release v0.8.9 false false $1)" "$(release v0.8.10 false false $1)")
  print -r -- "[${(j:,:)r}]" >"$TMP/releases.json"
}

releases "$good"
OMLX_RELEASES_JSON="$TMP/releases.json" engine check
check "check picks the newest stable release" equals "$(get latest)/$(get available)" "v0.8.10/true"

# A stand-in for an engine that is already installed.
mkdir -p "$APP/Contents/MacOS"
print '#!/bin/sh' >"$APP/Contents/MacOS/omlx-cli"; chmod +x "$APP/Contents/MacOS/omlx-cli"
print old-engine >"$APP/marker"
kept() { [[ "$(cat "$APP/marker" 2>/dev/null)" == old-engine && ! -e "$AI_ROOT/omlx/.staging" && ! -e "$AI_ROOT/omlx/.engine.lock" ]]; }

releases "$bad"
OMLX_RELEASES_JSON="$TMP/releases.json" engine install
check "a wrong checksum is refused" has "$OUT" "checksum"
check "  and the old engine is kept" kept
releases "$good"
OMLX_RELEASES_JSON="$TMP/releases.json" engine install
check "an engine from another signer is refused" has "$OUT" "not signed by the oMLX developer"
check "  and the old engine is kept" kept
rm "$dmg_dir/src/oMLX.app/Contents/_CodeSignature/CodeResources"
hdiutil create -quiet -ov -volname fake -srcfolder "$dmg_dir/src" -format UDZO "$dmg_dir/broken.dmg"
OMLX_DMG="$dmg_dir/broken.dmg" engine install
check "a local image must pass codesign too" has "$OUT" "signature is invalid"
check "  and the old engine is kept" kept

mkdir -p "$OMLX_AGENT_DIR"
plutil -create xml1 "$OMLX_AGENT_DIR/$OMLX_LABEL.plist"
plutil -insert ProgramArguments -json '["/somewhere/else/omlxctl","serve"]' "$OMLX_AGENT_DIR/$OMLX_LABEL.plist"
OMLX_NO_LAUNCHD=0 OMLX_DMG="$dmg_dir/fake.dmg" engine install
check "another install's LaunchAgent is not taken over" has "$OUT" "already owns"
rm -rf "$OMLX_AGENT_DIR" "$AI_ROOT"

# install.sh against a fixture release of a small signed app.
w="$TMP/widget" && mkdir -p "$w/oMLX Widget.app/Contents/MacOS" "$w/apps"
cp /usr/bin/true "$w/oMLX Widget.app/Contents/MacOS/OMLXWidget"
plutil -create xml1 "$w/oMLX Widget.app/Contents/Info.plist"
plutil -insert CFBundleExecutable -string OMLXWidget "$w/oMLX Widget.app/Contents/Info.plist"
plutil -insert CFBundleIdentifier -string test.widget "$w/oMLX Widget.app/Contents/Info.plist"
codesign --force -s - "$w/oMLX Widget.app" 2>/dev/null
ditto -c -k --keepParent "$w/oMLX Widget.app" "$w/oMLX-Widget.zip"
widget_release() {
  print -r -- "{\"assets\":[{\"name\":\"oMLX-Widget.zip\",\"browser_download_url\":\"file://$w/oMLX-Widget.zip\",\"digest\":\"$1\"}]}" >"$w/release.json"
}
installer() {
  OMLX_WIDGET_DIR="$w/apps" OMLX_WIDGET_RELEASE_JSON="$w/release.json" OMLX_NO_OPEN=1 \
    zsh -f <"$REPO/install.sh" >"$w/log" 2>&1
}
widget_release "$bad"
check "install.sh refuses a wrong checksum" eval '! installer && [[ ! -e "$w/apps/oMLX Widget.app" ]]'
widget_release "sha256:$(shasum -a 256 "$w/oMLX-Widget.zip" | awk '{print $1}')"
check "install.sh installs the app" eval 'installer && [[ -x "$w/apps/oMLX Widget.app/Contents/MacOS/OMLXWidget" ]]'
check "install.sh moves an existing copy aside" eval 'installer && [[ -d "$w/apps/oMLX Widget.app.old" ]]'

# ── with a real engine ───────────────────────────────────────────────────────
helpers() {  # processes belonging to this test run
  ps -axo pid=,command= | grep -E "dns-sd -R .* $OMLX_PORT\$|caffeinate -i -s -w ${1:-0}\$|$CTL serve" | grep -v grep
}
gone() {
  local i
  for i in {1..25}; do
    [[ -z "$(helpers $1)" ]] && ! lsof -nP -iTCP:$OMLX_PORT -sTCP:LISTEN >/dev/null && return 0
    sleep 0.2
  done
  helpers $1; return 1
}
http() {  # http <key or ""> <path> [host]: keys go through stdin, not arguments
  if [[ -n "$1" ]]; then print -r -- "Authorization: Bearer $1"; else print "X-None: 1"; fi \
    | curl -s -o /dev/null -w '%{http_code}' --max-time 10 -H @- "http://${3:-127.0.0.1}:$OMLX_PORT$2"
}
key() { plutil -extract "$1" raw -o - "$SETTINGS"; }
server_pid() { head -1 "$AI_ROOT/omlx/data/server.pid"; }
version() { get version; }

live() {
  lsof -nP -iTCP:$OMLX_PORT -sTCP:LISTEN >/dev/null && { check "port $OMLX_PORT is free" false; return; }
  export OMLX_DMG="$REAL_DMG"

  engine install
  check "install from a disk image" equals "$(get kind)/$(get running)/$RC" "app/true/0"
  check "  progress and result are JSON only" only_json
  check "settings.json is mode 600" equals "$(stat -f %Lp "$SETTINGS")" 600
  check "new installs check keys" equals "$(key auth.skip_api_key_verification)" false
  check "not shared: listening on loopback only" eval \
    'lsof -nP -iTCP:$OMLX_PORT -sTCP:LISTEN | grep -q "127.0.0.1:$OMLX_PORT"'

  engine share on
  local pairing="$(get pairing)" pid="$(server_pid)"
  local sub="${pairing#*\#}" main="$(key auth.api_key)"
  check "share on" equals "$(get enabled)" true
  check "pairing carries the sub key, not the main key" eval \
    '[[ -n "$sub" && "$sub" == "$(key auth.sub_keys.0.key)" && "$pairing" != *"$main"* ]]'
  check "sub key entry is widget-clients" equals "$(key auth.sub_keys.0.name)" widget-clients
  check "no key: models 401" equals "$(http '' /v1/models)" 401
  check "no key: chat 401" equals "$(curl -s -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' -d '{"model":"x","messages":[{"role":"user","content":"hi"}]}' $BASE/v1/chat/completions)" 401
  check "sub key lists models" equals "$(http $sub /v1/models/status)" 200
  local p
  for p in global-settings models stats; do
    check "sub key is refused on /admin/api/$p" eval '[[ "$(http $sub /admin/api/$p)" == 40[13] ]]'
    check "main key works on /admin/api/$p" equals "$(http $main /admin/api/$p)" 200
  done
  local ip="$(ipconfig getifaddr en0 2>/dev/null || ipconfig getifaddr en1 2>/dev/null)"
  if [[ -n "$ip" ]]; then
    check "over the network: no key 401, sub key 200" equals "$(http '' /v1/models $ip)/$(http $sub /v1/models $ip)" 401/200
  fi
  check "Bonjour advert and caffeinate are running" eval \
    '[[ "$(helpers $pid)" == *dns-sd* && "$(helpers $pid)" == *caffeinate* ]]'
  check "no key appears in any process argument" eval \
    '! ps -axo command= | grep -F -e "$sub" -e "$main" | grep -qv grep'

  engine share newkey
  local new="$(get pairing)"; new="${new#*\#}"
  check "newkey replaces the client key" eval '[[ -n "$new" && "$new" != "$sub" ]]'
  check "  old key revoked, new key works" equals "$(http $sub /v1/models)/$(http $new /v1/models)" 401/200

  pid="$(server_pid)"
  kill -9 $pid
  check "a crashed server takes its helpers with it" gone $pid

  engine start; pid="$(server_pid)"
  engine stop
  check "stop" equals "$(get running)/$RC" false/0
  check "  dns-sd, caffeinate and the server are gone" gone $pid

  engine share off
  check "share off" equals "$(get enabled)/$(get pairing)" "false/"
  check "  no advert when not shared" equals "$(helpers | grep -c dns-sd)" 0

  OMLX_TEST_FAIL_HEALTH=1 engine install
  check "a failing update is rolled back" has "$OUT" "previous one was restored"
  engine status
  check "  the old engine is running again" equals "$(get kind)/$(get running)" app/true
  check "  no leftovers" eval '[[ ! -e "$APP.old" && ! -e "$AI_ROOT/omlx/.engine.lock" && ! -e "$AI_ROOT/omlx/.staging" ]]'

  # A legacy source install: a .venv and an omlxctl written by the old installer.
  engine stop
  local kept_app="$TMP/kept/oMLX.app" venv="$AI_ROOT/omlx/.venv/bin"
  mkdir -p "$TMP/kept" "$venv" && mv "$APP" "$kept_app"
  local res="$kept_app/Contents/Resources"
  print -r -- "#!/bin/zsh
exec '$kept_app/Contents/MacOS/omlx-cli' \"\$@\"" >"$venv/omlx"
  print -r -- "#!/bin/zsh
PYTHONHOME='$res/Python/cpython-3.11' PYTHONPATH='$res/Python/framework-mlx-base/lib/python3.11/site-packages' \\
  exec '$res/Python/cpython-3.11/bin/python3' \"\$@\"" >"$venv/python"
  chmod +x "$venv/omlx" "$venv/python"
  print -r -- "#!/bin/zsh
# oMLX control script. Generated by install.sh — safe to edit.
PORT=\"\${OMLX_PORT:-$OMLX_PORT}\"" >"$CTL"
  rm -f "$AI_ROOT/omlx/data/port"
  ( unset OMLX_PORT; zsh -f "$ENGINE" share on ) >"$TMP/out" 2>"$TMP/err"; OUT="$(tail -1 "$TMP/out")"
  check "legacy venv: share on keeps its custom port" has "$(get pairing)" ":$OMLX_PORT#"
  engine status
  check "  and runs from the venv" equals "$(get kind)/$(get running)" venv/true
  check "  the old omlxctl is backed up" eval '[[ -f "$CTL.bak" ]]'
  engine install
  check "legacy venv upgrades to the app engine" equals "$(get kind)/$(get running)" app/true
  engine share status
  check "  and stays shared with the same key" equals "$(get pairing | sed 's/.*#//')" "$new"
  engine stop

  # hermes.py with the engine's Python (it has PyYAML), in a throwaway home.
  local r="$APP/Contents/Resources" home="$TMP/hermes"
  mkdir -p "$home" && print 'model: {provider: openai}' >"$home/config.yaml" && chmod 644 "$home/config.yaml"
  hermes() {
    PYTHONHOME="$r/Python/cpython-3.11" PYTHONDONTWRITEBYTECODE=1 \
    PYTHONPATH="$r/Python/framework-mlx-base/lib/python3.11/site-packages" \
      "$r/Python/cpython-3.11/bin/python3" "$REPO/Resources/hermes.py" "$@"
  }
  print -r -- "$new" | hermes apply --home "$home" --model m --base-url "$BASE/v1" --api-key-stdin >/dev/null
  check "hermes.py takes the key from stdin" grep -q "$new" "$home/config.yaml"
  check "  config and backup are mode 600" equals "$(stat -f %Lp "$home"/config.yaml* | sort -u)" 600
  check "  there is no --api-key argument" eval \
    '! hermes apply --home "$home" --model m --base-url x --api-key zzz >/dev/null 2>&1'
}

if [[ -n "$REAL_DMG" ]]; then live
else print "skip - real engine tests (set OMLX_DMG to run them)"; fi

print "\n$PASS passed, $FAIL failed"
(( FAIL == 0 ))
