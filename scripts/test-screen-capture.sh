#!/usr/bin/env bash
# Take a real screenshot through the extension in an isolated GNOME Shell.
# Checks access control, the encoded image, and that the card stays out of it.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/gnome-test-env.sh
mkdir -p "$sandbox/project/scripts"
cp -r gnome-extension "$sandbox/project/"
cp scripts/reload-extension.sh "$sandbox/project/scripts/"
cd "$sandbox/project"
bash scripts/reload-extension.sh --install

cat > "$sandbox/app.py" <<'PY'
import io, json, os, sys, time
import gi
gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib
from PIL import Image

APP = "io.github.justwhisper.App"
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
owned = []
Gio.bus_own_name_on_connection(bus, APP, Gio.BusNameOwnerFlags.NONE,
                               lambda *_: owned.append(True), None)
ctx = GLib.MainContext.default()
deadline = time.time() + 5
while not owned and time.time() < deadline:
    ctx.iteration(False)
    time.sleep(0.01)
assert owned, "could not own the app name"
time.sleep(0.5)  # Let the extension's name watcher see the owner.
for _ in range(20):
    ctx.iteration(False)

def card(phase, answer=""):
    state = {"visible": True, "phase": phase, "activity": "Ekrana bakıyorum…",
             "turns": [{"id": 3, "question": "Ekranımda ne var?", "answer": answer,
                        "sources": [], "screen": True}],
             "tools_approved": False, "approval_id": None, "error": None}
    bus.emit_signal(None, "/io/github/justwhisper/App", "io.github.justwhisper.Overlay",
                    "AssistantCard", GLib.Variant("(s)", (json.dumps(state),)))
    bus.flush_sync(None)

card("thinking")
time.sleep(1.2)  # The card drops out of the panel.
reply = bus.call_sync("io.github.justwhisper.Overlay", "/io/github/justwhisper/Screen",
                      "io.github.justwhisper.Screen", "Capture", GLib.Variant("(t)", (3,)),
                      GLib.VariantType("(ays)"), Gio.DBusCallFlags.NONE, 10000, None)
data, mime = reply.unpack()
data = bytes(data)
assert mime == "image/jpeg", mime
image = Image.open(io.BytesIO(data)).convert("RGB")
assert image.size == (1366, 768), image.size
# The black card hangs below the clock. The screenshot must show the desktop.
x, y = image.size[0] // 2, 110
pixel = image.getpixel((x, y))
assert sum(pixel) > 60, f"card leaked into the screenshot: {pixel}"
# The default wallpaper is colourful. A grey capture means a channel was lost.
spread = max(max(p) - min(p) for p in image.resize((64, 36)).getdata())
assert spread > 40, f"screenshot looks greyscale (channel spread {spread})"
if os.environ.get("JW_CAPTURE_SHOT"):
    open(os.environ["JW_CAPTURE_SHOT"], "wb").write(data)
time.sleep(1.2)  # Let the flight land before the card answers.
card("ready", "Masaüstü görünüyor.")
time.sleep(0.6)
print(f"capture ok {len(data)} bytes, desktop pixel {pixel}", flush=True)
PY

export sandbox
if ! timeout -k 2 40 dbus-run-session -- bash -eu >"$sandbox/test.log" 2>&1 <<'TEST'
gnome-shell --headless --wayland --no-x11 --virtual-monitor 1366x768 --force-animations \
    >"$HOME/shell.log" 2>&1 &
pid=$!
trap 'kill "$pid" || true; wait "$pid" || true' EXIT
gdbus wait --session --timeout 15 io.github.justwhisper.Overlay
for _ in {1..50}; do
    gdbus introspect --session --dest io.github.justwhisper.Overlay \
        --object-path /io/github/justwhisper/Screen 2>/dev/null | grep -q Capture && break
    sleep 0.1
done
# Any other client is refused.
if out=$(gdbus call --session --dest io.github.justwhisper.Overlay \
    --object-path /io/github/justwhisper/Screen \
    --method io.github.justwhisper.Screen.Capture 1 2>&1); then
    echo "stranger got a screenshot" >&2
    exit 1
fi
[[ "$out" == *AccessDenied* ]] || { echo "$out" >&2; exit 1; }
python3 -I "$sandbox/app.py"
sleep 0.3
if grep -E "JS ERROR|Just Whisper:|TypeError|ReferenceError" "$HOME/shell.log"; then
    exit 1
fi
TEST
then
    cat "$sandbox/test.log" "$sandbox/shell.log" >&2 || true
    exit 1
fi
cat "$sandbox/test.log"
echo 'Screen capture OK'
