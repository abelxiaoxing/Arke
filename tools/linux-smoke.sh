#!/bin/bash
# Starts the real Arke on the display server the environment names and checks, from its own log,
# which display backend it connected to and that it listed a test folder. With the input method
# tools installed, types a Chinese folder name through Fcitx5 into the address bar and follows
# where it navigates. For a terminal: one PASS or FAIL line per check.
#
#   tools/linux-smoke.sh <arke> <folder>          the window, the listing
#   ARKE_SMOKE_IME=1 tools/linux-smoke.sh ...     and the address bar through Fcitx5
#
# Needs a running X server (`DISPLAY`) or Wayland compositor (`WAYLAND_DISPLAY`); for the IME
# steps Fcitx5 with its pinyin engine, `xdotool` and ImageMagick (`import`) on X11, `wtype` and
# `grim` on Wayland. Screenshots land in `ARKE_SMOKE_SHOTS` (a folder; skipped when unset).
# Arke's settings and state go to a temporary folder: nothing of the user's is read or written.
set -u

arke=$(readlink -f "${1:?usage: linux-smoke.sh <arke> <folder>}")
folder=$(readlink -f "${2:?usage: linux-smoke.sh <arke> <folder>}")
shots=${ARKE_SMOKE_SHOTS:-}
[ -n "$shots" ] && mkdir -p "$shots"

# Whether a program is running, zombies aside (`pgrep` counts those: a container's init that
# doesn't reap leaves the Fcitx5 of an earlier run standing as one).
runs() { ps -eo stat=,comm= | awk -v name="$1" '$1 !~ /^Z/ && $2 == name { found = 1 } END { exit !found }'; }

# Arke's own folders, apart from the user's.
private=$(mktemp -d)
trap 'rm -rf "$private"' EXIT
export XDG_CONFIG_HOME="$private/config" XDG_STATE_HOME="$private/state" \
    XDG_CACHE_HOME="$private/cache" XDG_DATA_HOME="$private/data"
state="$XDG_STATE_HOME/arke"
mkdir -p "$XDG_CONFIG_HOME" "$state" "$XDG_CACHE_HOME" "$XDG_DATA_HOME"
log="$state/arke.log"

# Everything Arke logs: the file of release builds, and the terminal's of debug builds.
log_of() { cat "$log" "$private/stderr.log" 2>/dev/null; }
count() { # count <extended regex>: the lines of the log that match
    log_of | grep -cE "$1"
}

# ── The window and the listing ───────────────────────────────────────────────────────────────
# The startup benchmark opens the window the normal way, waits for the first full listing and
# exits: it reads no settings and writes none.
"$arke" "$folder" --bench startup --bench-out "$private/bench.txt" > "$private/stderr.log" 2>&1 &
pid=$!
for _ in $(seq 60); do kill -0 "$pid" 2>/dev/null || break; sleep 1; done
kill "$pid" 2>/dev/null
wait "$pid" 2>/dev/null

fails=0
check() { # check <name> <ok>
    if [ "$2" = 0 ]; then echo "PASS $1"; else echo "FAIL $1"; fails=$((fails + 1)); fi
}

backend=$(log_of | sed -n 's/.*display backend: \([A-Za-z0-9]*\).*/\1/p' | head -1)
listed=$(count "listed [0-9]+ entries.*[[:space:]]${folder//./\\.}$")
frame=$(count "cold start: first frame")
[ "$backend" = X11 ] || [ "$backend" = Wayland ]; check "display backend is a display server ($backend)" $?
[ "$listed" -ge 1 ]; check "the folder is listed ($listed listing(s) of $folder)" $?
[ "$frame" -ge 1 ]; check "a first frame was drawn" $?
log_of | grep -E "display backend|listed [0-9]+ entries|cold start" | head -5 | sed 's/^/     /'


[ "${ARKE_SMOKE_IME:-0}" = 1 ] || exit "$fails"

# ── The address bar through Fcitx5 ───────────────────────────────────────────────────────────
# The folder to reach by typing its name in Chinese: 报告 (pinyin "baogao").
target="$folder/报告"
mkdir -p "$target"
shot() { [ -n "$shots" ] || return 0; case "$backend" in
    X11) import -window root "$shots/$1.png" 2>/dev/null ;;
    Wayland) grim "$shots/$1.png" 2>/dev/null ;;
esac; }

if [ "$backend" = X11 ]; then
    have=$(command -v xdotool >/dev/null && echo yes)
    # An X11 program finds its input method through XMODIFIERS, as the desktop's session sets
    # it (im-config, /etc/environment); without it GPUI connects to none.
    export XMODIFIERS=${XMODIFIERS:-@im=fcitx}
    # Through the window manager when there is one (none in a bare Xvfb), else directly. Then
    # the pointer over the window: GPUI asks the X input method for an input context as the
    # window takes the focus, and sends that request with the next the pointer makes it send
    # (a cursor change), which a user's moving to the window always does.
    focus() {
        local wid
        wid=$(xdotool search --name ' - Arke' | head -1)
        xdotool windowactivate --sync "$wid" 2>/dev/null
        [ "$(xdotool getwindowfocus 2>/dev/null)" = "$wid" ] ||
            xdotool windowfocus --sync "$wid"
        xdotool mousemove --window "$wid" 300 200
    }
    address_bar() { xdotool key --clearmodifiers ctrl+l; }
    type_text() { xdotool type --delay 120 "$1"; }
    key() { xdotool key --clearmodifiers "$1"; }
else
    have=$(command -v wtype >/dev/null && echo yes)
    # The compositor's own way to the window: a desktop's gives a new window the keyboard, a
    # headless one's may not (no seat keyboard until `wtype` brings one).
    focus() {
        swaymsg -q "[app_id=arke] focus" 2>/dev/null && return 0
        hyprctl dispatch focuswindow class:arke >/dev/null 2>&1
    }
    address_bar() { wtype -M ctrl -k l -m ctrl; }
    type_text() { wtype -d 120 "$1"; }
    key() { wtype -k "$1"; }
    # A headless compositor (sway's headless backend) has no input device: its seat is given no
    # keyboard, so no window is told it has the keyboard, and keys sent later arrive without
    # that. A key held from before the window opens, with a keyboard of its own, does it; a
    # desktop has one already (swaymsg says so where it can).
    if command -v swaymsg >/dev/null &&
        [ -z "$(swaymsg -t get_inputs -r 2>/dev/null | grep -o '"type": "keyboard"')" ]; then
        wtype -P caps_lock -s 30000 -p caps_lock >/dev/null 2>&1 &
        sleep 0.5
    fi
fi
[ "$have" = yes ] && command -v fcitx5-remote >/dev/null; check "the input method tools are installed" $?
[ "$fails" -eq 0 ] || exit "$fails"

# Fcitx5 needs a session bus (`dbus-run-session` around this script where there is none). The
# desktop's own is used where there is one (with the user's engines); else one is started for
# this display with a profile that has the pinyin engine, which Fcitx5's generated profile
# hasn't (a keyboard layout only), so that "baogao" has a candidate.
mkdir -p "$XDG_CONFIG_HOME/fcitx5"
cat > "$XDG_CONFIG_HOME/fcitx5/profile" <<'PROFILE'
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=pinyin
[Groups/0/Items/0]
Name=keyboard-us
Layout=
[Groups/0/Items/1]
Name=pinyin
Layout=
[GroupOrder]
0=Default
PROFILE
if [ "$backend" = X11 ]; then
    if ! xprop -root XIM_SERVERS 2>/dev/null | grep -q fcitx; then
        fcitx5 -d 2>"$private/fcitx5.log"
        ours=yes
    fi
elif runs fcitx5; then
    :
else
    fcitx5 -d 2>"$private/fcitx5.log"
    ours=yes
fi
# Where this script started Fcitx5: it owns its name on the session bus before anything asks
# it, or the question makes the bus start another one, with no display (ListNames doesn't ask).
if [ "${ours:-no}" = yes ]; then
    for _ in $(seq 40); do
        dbus-send --session --print-reply --dest=org.freedesktop.DBus \
            /org/freedesktop/DBus org.freedesktop.DBus.ListNames 2>/dev/null |
            grep -q '"org.fcitx.Fcitx5"' && break
        sleep 0.25
    done
fi
for _ in $(seq 40); do
    state=$(fcitx5-remote 2>/dev/null)
    [ -n "$state" ] && break
    sleep 0.25
done
sleep 1
fcitx5-remote > /dev/null; check "Fcitx5 answers" $?
[ "$fails" -eq 0 ] || exit "$fails"

"$arke" "$folder" > "$private/stderr.log" 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null; rm -rf "$private"' EXIT
sleep 6
focus
key Escape # the setup guide of a first run, which has the keyboard then
sleep 0.7
# fcitx5-remote: 0 no input context for the focused window, 1 one, inactive, 2 one, active. The
# context is made as the address bar takes the keyboard focus; where that takes a second try
# (the window's first moments), it is given the focus and asked again.
state=0
for attempt in 1 2 3; do
    address_bar
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        state=$(fcitx5-remote)
        [ "$state" != 0 ] && break
        sleep 0.3
    done
    [ "$state" != 0 ] && break
    focus
    sleep 0.5
done
[ "$state" != 0 ]; check "Fcitx5 has an input context for the address bar (state $state)" $?
# Chinese on: the keys go through the input method. Asked more than once: the context was
# made a moment ago and the method finishes taking it in its own time.
state=0
for _ in 1 2 3 4 5; do
    fcitx5-remote -o
    sleep 0.8
    state=$(fcitx5-remote)
    [ "$state" = 2 ] && break
done
[ "$state" = 2 ]; check "Fcitx5 is switched on for it (state $state)" $?
[ "$fails" -eq 0 ] || exit "$fails"
type_text "baogao"
sleep 1.5
shot 1-preedit
key space # the first candidate: 报告
sleep 1
shot 2-committed
key Return # no composition now: the address bar navigates
sleep 3
shot 3-navigated
kill "$pid" 2>/dev/null
wait "$pid" 2>/dev/null

reached=$(count "listed [0-9]+ entries.*[[:space:]]${target}$")
[ "$reached" -ge 1 ]; check "报告 typed with Fcitx5 in the address bar navigates to $target" $?
echo "     listings of $target: $reached"
[ -n "$shots" ] && echo "     screenshots: $shots/{1-preedit,2-committed,3-navigated}.png"
exit "$fails"
