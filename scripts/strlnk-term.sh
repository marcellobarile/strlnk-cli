#!/usr/bin/env bash
# Opens strlnk in the best installed terminal with a throwaway configuration.
# The user's terminal config (theme, palette, opacity, blur, padding) is not
# loaded, so the TUI shows its own phosphor colours.
#
# Order: Ghostty, Kitty, WezTerm (all speak the Kitty graphics protocol).
# Usage: scripts/strlnk-term.sh [strlnk args...]
#   e.g. scripts/strlnk-term.sh --lat 25.997 --lon -97.156
# Env:   STRLNK_FONT_SIZE (default 12), STRLNK_COLS (180), STRLNK_ROWS (50)
set -euo pipefail

BG="#030d06"
FG="#a0ffaa"
FONT_SIZE="${STRLNK_FONT_SIZE:-12}"
COLS="${STRLNK_COLS:-180}"
ROWS="${STRLNK_ROWS:-50}"

root="$(cd "$(dirname "$0")/.." && pwd)"
bin="$root/target/release/strlnk"
if [[ ! -x "$bin" || -n "$(find "$root/src" "$root/Cargo.toml" -newer "$bin" -print -quit)" ]]; then
  (cd "$root" && cargo build --release -q)
fi

cmd="$(printf '%q ' "$bin" "$@")"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/strlnk-term.XXXXXX")"

app() {
  for dir in /Applications "$HOME/Applications"; do
    [[ -d "$dir/$1.app" ]] && { echo "$dir/$1.app"; return 0; }
  done
  return 1
}

if ghostty="$(app Ghostty)"; then
  cat >"$tmp/ghostty.conf" <<EOF
background = $BG
foreground = $FG
cursor-color = $FG
background-opacity = 1
background-blur = false
font-size = $FONT_SIZE
window-width = $COLS
window-height = $ROWS
window-padding-x = 0
window-padding-y = 0
window-padding-color = extend
window-save-state = never
confirm-close-surface = false
quit-after-last-window-closed = true
command = $cmd
EOF
  # Ghostty reads the file at startup; `open` returns at once, so the
  # directory is removed a little later.
  open -na "$ghostty" --args --config-default-files=false --config-file="$tmp/ghostty.conf"
  (sleep 10; rm -rf "$tmp") >/dev/null 2>&1 &
elif kitty="$(app kitty)"; then
  trap 'rm -rf "$tmp"' EXIT
  "$kitty/Contents/MacOS/kitty" --config NONE \
    -o background="$BG" -o foreground="$FG" -o cursor="$FG" \
    -o background_opacity=1 -o font_size="$FONT_SIZE" \
    -o initial_window_width="${COLS}c" -o initial_window_height="${ROWS}c" \
    -o window_padding_width=0 -o remember_window_size=no \
    -o confirm_os_window_close=0 \
    "$bin" "$@"
elif wezterm="$(app WezTerm)"; then
  trap 'rm -rf "$tmp"' EXIT
  "$wezterm/Contents/MacOS/wezterm" -n \
    --config "colors={background='$BG',foreground='$FG',cursor_bg='$FG'}" \
    --config window_background_opacity=1.0 --config font_size="$FONT_SIZE" \
    --config initial_cols="$COLS" --config initial_rows="$ROWS" \
    --config "window_padding={left=0,right=0,top=0,bottom=0}" \
    --config window_close_confirmation="'NeverPrompt'" \
    start --always-new-process -- "$bin" "$@"
else
  rm -rf "$tmp"
  echo "strlnk-term: no Ghostty, Kitty or WezTerm found in /Applications" >&2
  echo "strlnk-term: other terminals work with: $bin --braille ..." >&2
  exit 1
fi
