#!/usr/bin/env bash
# Drive only the Arke process we start. Never kill another Arke, type a password, change a
# default application, or use the user's Arke profile. The optional elevation check uses the
# clipboard; enable it only when it is OK to replace the current selection.
set -euo pipefail
usage() { echo 'usage: linux-desktop-check.sh <arke> [screenshot-directory]'; }
if [[ ${1:-} == --help ]]; then usage; exit; fi
[[ $# -ge 1 && $# -le 2 ]] || { usage >&2; exit 2; }
arke=$(realpath "$1"); [[ -x $arke ]] || { echo "not executable: $arke" >&2; exit 2; }
for cmd in hyprctl jq grim wtype fcitx5-remote; do command -v "$cmd" >/dev/null; done
if [[ -z ${HYPRLAND_INSTANCE_SIGNATURE:-} || -z ${WAYLAND_DISPLAY:-} ]]; then
    # An SSH shell may not have inherited the compositor environment. Read just these keys.
    portal=$(pgrep -u "$(id -u)" -of '(^|/)xdg-desktop-portal( |$)')
    while IFS= read -r -d '' var; do
        case "$var" in WAYLAND_DISPLAY=*|DISPLAY=*|HYPRLAND_INSTANCE_SIGNATURE=*|XDG_RUNTIME_DIR=*|DBUS_SESSION_BUS_ADDRESS=*|XDG_CURRENT_DESKTOP=*) export "$var";; esac
    done < "/proc/$portal/environ"
fi
unlocked() { ! pgrep -u "$(id -u)" -x hyprlock >/dev/null; }
unlocked || { echo 'Unlock the desktop before running this check.' >&2; exit 3; }
before=$(hyprctl activewindow -j | jq -er .address)
work=$(mktemp -d); shots=${2:-$(mktemp -d -t arke-desktop-shots.XXXXXXXX)}; mkdir -p "$shots"
pid=''
focus_window() {
    # Old compositors take the dispatcher and argument separately; Lua configurations use hl.dsp.
    hyprctl dispatch focuswindow "$1" >/dev/null 2>&1 ||
        hyprctl dispatch "hl.dsp.focus({window = \"$1\"})" >/dev/null
}
return_focus() {
    focus_window footclient || focus_window "address:$before" || :
    fcitx5-remote -o >/dev/null 2>&1 || :
}
cleanup() {
    [[ -z $pid ]] || { kill "$pid" 2>/dev/null || :; wait "$pid" 2>/dev/null || :; }
    [[ ! -d $work/read-only ]] || chmod u+w "$work/read-only"
    rm -rf -- "$work"; return_focus
}
trap cleanup EXIT; trap 'exit 130' INT; trap 'exit 143' TERM
export XDG_CONFIG_HOME="$work/config" XDG_DATA_HOME="$work/data" XDG_CACHE_HOME="$work/cache" XDG_STATE_HOME="$work/state"
mkdir -p "$XDG_CONFIG_HOME/arke" "$work/source" "$work/read-only" "$work/ime/报告"
printf '%s\n' '{"onboarding_done":true,"onboarding_offered":true,"language":"en"}' > "$XDG_CONFIG_HOME/arke/settings.json"
printf 'Arke desktop check\n' > "$work/source/notes.txt"
ARKE_LOG_STDERR=1 "$arke" --no-resident "$work/source" >"$shots/arke.log" 2>&1 & pid=$!
address=''
for ((n=0; n<100; n++)); do
    address=$(hyprctl clients -j | jq -r --argjson p "$pid" 'first(.[] | select(.pid == $p and .mapped and .class == "arke") | .address) // empty')
    [[ -z $address ]] || break; kill -0 "$pid"; sleep .1
done
[[ -n $address ]] || { echo 'Arke did not open its window.' >&2; exit 1; }
focus() { focus_window "address:$address"; sleep .25; }
active() { unlocked && hyprctl activewindow -j | jq -e --argjson p "$pid" '.pid == $p' >/dev/null; }
keys() { active || { echo 'Focus changed; no keys sent.' >&2; exit 1; }; wtype "$@"; }
shot() {
    local rect
    active || { echo 'Not capturing a different application.' >&2; exit 1; }
    rect=$(hyprctl activewindow -j | jq -er '"\(.at[0]),\(.at[1]) \(.size[0])x\(.size[1])"')
    grim -g "$rect" "$shots/$1.png"
}
go() {
    focus; keys -M ctrl -k l -m ctrl; fcitx5-remote -c; sleep .2
    keys "$1"; keys -k Return; sleep .5
}
if [[ ${ARKE_CHECK_IME:-0} == 1 ]]; then
    go "$work/ime"; keys -M ctrl -k l -m ctrl; fcitx5-remote -o; sleep .7
    [[ $(fcitx5-remote) == 2 ]] || { echo 'No active Fcitx5 input context.' >&2; exit 1; }
    keys -d 120 baogao; sleep 1; shot ime-preedit
    keys -k space; sleep .5; shot ime-committed; keys -k Return
    reached() { awk -v target="$work/ime/报告" '/listed [0-9]+ entries/ && $NF == target { found=1 } END { exit !found }' "$shots/arke.log"; }
    for ((n=0; n<40; n++)); do reached && break; sleep .15; done
    reached || { echo 'Arke did not list the folder named by the IME commit.' >&2; exit 1; }
    shot ime-navigated; echo 'PASS Fcitx5 committed 报告 and Arke navigated there'
    go "$work/source"
fi
focus; keys -k Escape; keys -k Down; keys -M alt -k Return -m alt; sleep .8; shot properties
keys -k Escape; focus; keys -M shift -k F10 -m shift; sleep .5; shot menu
keys -k End -k Right; sleep .5; shot more-options; keys -k Escape -k Escape
focus; keys -M shift -k F10 -m shift; sleep .4; keys -k w; sleep .8; shot open-with; keys -k Escape -k Escape
if [[ ${ARKE_CHECK_ELEVATE:-0} == 1 ]]; then
    chmod 0555 "$work/read-only"; focus; keys -M ctrl -k c -m ctrl; sleep .3
    go "$work/read-only"; keys -M ctrl -k v -m ctrl
    echo 'Authenticate in the desktop or Arke dialog if prompted. No password is read by this script.'
    for ((n=0; n<120; n++)); do [[ ! -f $work/read-only/notes.txt ]] || break; sleep 1; done
    cmp "$work/source/notes.txt" "$work/read-only/notes.txt"; echo 'PASS copied into the read-only directory'
fi
printf 'Captured %s. Inspect the screenshots for menu contents, metadata and chooser; capture alone is not a pass.\n' "$shots"
