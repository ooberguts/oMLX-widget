#!/bin/zsh
# Install oMLX Widget from its latest GitHub release. Needs no developer tools.
#
#   curl -fsSL https://raw.githubusercontent.com/ooberguts/oMLX-widget/main/install.sh | zsh
#
# The app sets up the oMLX engine itself on first launch.
# For tests: OMLX_WIDGET_DIR, OMLX_WIDGET_RELEASE_JSON, OMLX_NO_OPEN=1.

# Everything is inside a function so a cut-off download runs nothing.
omlx_widget_install() {
  setopt local_options pipefail
  local repo="ooberguts/oMLX-widget" asset="oMLX-Widget.zip" name="oMLX Widget.app"
  die() { print -u2 -- "Error: $1"; return 1; }

  [[ "$(uname -s)" == Darwin ]] || { die "this is a macOS app"; return 1; }
  [[ "$(sysctl -n hw.optional.arm64 2>/dev/null)" == 1 ]] \
    || { die "oMLX Widget needs a Mac with Apple Silicon"; return 1; }

  local work
  work="$(mktemp -d "${TMPDIR:-/tmp}/omlx-widget.XXXXXX")" || { die "no temporary folder"; return 1; }
  {
    local json="$work/release.json" proto='=https'
    if [[ -n "${OMLX_WIDGET_RELEASE_JSON:-}" ]]; then
      cp "$OMLX_WIDGET_RELEASE_JSON" "$json" || { die "cannot read the release file"; return 1; }
      proto='=https,file'
    else
      curl -fsSL --proto '=https' --max-time 30 -o "$json" \
        "https://api.github.com/repos/$repo/releases/latest" \
        || { die "could not reach GitHub to find the latest release"; return 1; }
    fi

    local i=0 found url="" digest=""
    while found="$(plutil -extract assets.$i.name raw -o - "$json" 2>/dev/null)"; do
      if [[ "$found" == "$asset" ]]; then
        url="$(plutil -extract assets.$i.browser_download_url raw -o - "$json" 2>/dev/null)"
        digest="$(plutil -extract assets.$i.digest raw -o - "$json" 2>/dev/null)"
        break
      fi
      (( i++ ))
    done
    [[ -n "$url" ]] || { die "the latest release has no $asset"; return 1; }
    [[ "$digest" == sha256:* ]] || { die "the release lists no checksum, so it cannot be verified"; return 1; }

    print "Downloading oMLX Widget..."
    curl -fL --progress-bar --proto "$proto" --proto-redir '=https' --retry 3 -o "$work/$asset" "$url" \
      || { die "the download failed"; return 1; }
    [[ "sha256:$(shasum -a 256 "$work/$asset" | awk '{print $1}')" == "$digest" ]] \
      || { die "the download does not match its published checksum; nothing was installed"; return 1; }

    ditto -x -k "$work/$asset" "$work/unpacked" || { die "could not unpack the download"; return 1; }
    local new="$work/unpacked/$name"
    [[ -d "$new" ]] || { die "the download does not contain $name"; return 1; }
    codesign --verify --deep --strict "$new" 2>/dev/null \
      || { die "the downloaded app is damaged; nothing was installed"; return 1; }

    local dir="${OMLX_WIDGET_DIR:-/Applications}"
    [[ -n "${OMLX_WIDGET_DIR:-}" || -w "$dir" ]] || dir="$HOME/Applications"
    mkdir -p "$dir" || { die "cannot create $dir"; return 1; }
    local dest="$dir/$name" old="$dir/$name.old"

    [[ -z "${OMLX_NO_OPEN:-}" ]] && pkill -x -U $UID OMLXWidget 2>/dev/null
    if [[ -e "$dest" ]]; then
      rm -rf "$old"
      mv "$dest" "$old" || { die "could not move the existing copy aside"; return 1; }
    fi
    if ! ditto "$new" "$dest"; then
      rm -rf "$dest"
      [[ -e "$old" ]] && mv "$old" "$dest"
      die "could not copy the app to $dir"; return 1
    fi

    print "Installed: $dest"
    [[ -e "$old" ]] && print "Previous copy kept at: $old"
    if [[ -e "$HOME/AI/apps/$name" && "$dest" != "$HOME/AI/apps/$name" ]]; then
      print "An older copy is still at $HOME/AI/apps/$name; you can delete it."
    fi
    [[ -n "${OMLX_NO_OPEN:-}" ]] || open "$dest"
  } always {
    rm -rf "$work"
  }
}
omlx_widget_install
