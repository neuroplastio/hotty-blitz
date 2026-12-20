#!/bin/bash
# The canvas in a hottyterm of its own, on this checkout's libhotty_blitz.
set -eu
demo=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$demo/../.." && pwd)
if [ ! -f "$root/target/release/libhotty_blitz.so" ]; then
    (cd "$root" && cargo build --release -p hotty-blitz)
fi
export LD_LIBRARY_PATH="$root/target/release${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
terminal=${HOTTYTERM_BIN:-"$root/../../hottyterm/hotty-0.13-ghostty/zig-out/bin/hottyterm"}
[ -x "$terminal" ] || terminal=hottyterm
exec "$terminal" --gtk-single-instance=false --title="Pod canvas" \
    --window-padding-x=0 --window-padding-y=0 --background=17181a \
    --window-width=142 --window-height=41 "$@" -e /usr/bin/python3 "$demo/canvas.py"
