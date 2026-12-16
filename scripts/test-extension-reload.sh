#!/usr/bin/env bash
# Exercise the real loader, including cached relative imports and failed swaps.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/gnome-test-env.sh
mkdir -p "$sandbox/project/scripts"
cp -r gnome-extension "$sandbox/project/"
cp scripts/reload-extension.sh "$sandbox/project/scripts/"
cd "$sandbox/project"

# Log the lifetime of actual card actors without touching the working tree.
sed -i '/this._shell.add_child(contentLayer);/a\
        console.log("JW-test open A");\
        this._shell.connect("destroy", () => console.log("JW-test close A"));' gnome-extension/card.js
bash scripts/reload-extension.sh --install
export extension
if ! timeout -k 2 25 dbus-run-session -- bash -eu >"$sandbox/test.log" 2>&1 <<'TEST'
gnome-shell --headless --wayland --no-x11 --virtual-monitor 1366x768 >"$HOME/shell.log" 2>&1 &
pid=$!
trap 'kill "$pid" || true; wait "$pid" || true' EXIT
gdbus wait --session --timeout 12 io.github.justwhisper.Overlay
reload() { bash scripts/reload-extension.sh; }
reload
sed -i 's/JW-test open A/JW-test open B/;s/JW-test close A/JW-test close B/' gnome-extension/card.js
reload
good=$(readlink "$extension/current")

cp gnome-extension/overlay.js "$HOME/good.js"
echo 'syntax error!' >> gnome-extension/overlay.js
if reload; then exit 1; fi
[[ $(readlink "$extension/current") == "$good" ]]

# Fail after creating the actors and subscriptions. Only the candidate should die.
cp "$HOME/good.js" gnome-extension/overlay.js
cp gnome-extension/card.js "$HOME/good-card.js"
sed -i 's/JW-test open B/JW-test open C/;s/JW-test close B/JW-test close C/' gnome-extension/card.js
cat >> gnome-extension/overlay.js <<'JS'
const enable = Overlay.prototype.enable;
Overlay.prototype.enable = function (...args) {
    enable.apply(this, args);
    throw new Error('test activation failure');
};
JS
if reload; then exit 1; fi
[[ $(readlink "$extension/current") == "$good" ]]

cp "$HOME/good.js" gnome-extension/overlay.js
cp "$HOME/good-card.js" gnome-extension/card.js
echo '.jw-card-shell { border-radius: 20px; }' >> gnome-extension/stylesheet.css
reload
[[ $(readlink "$extension/current") != "$good" ]]
cmp gnome-extension/stylesheet.css "$extension/current/stylesheet.css"
sed -n 's/.*JW-test //p' "$HOME/shell.log" > "$HOME/actual"
diff -u - "$HOME/actual" <<'EXPECTED'
open A
open B
close A
open C
close C
open B
close B
EXPECTED
TEST
then
    cat "$sandbox/test.log" "$sandbox/shell.log" >&2
    exit 1
fi
echo 'Extension reload OK'
