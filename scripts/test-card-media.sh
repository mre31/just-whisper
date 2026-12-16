#!/usr/bin/env bash
# Render answer images and clickable links in an isolated GNOME Shell.
# Set JW_MEDIA_SHOT=/path.png to also save a screenshot of the card.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/gnome-test-env.sh
cp gnome-extension/{card.js,markdown.js,metadata.json,stylesheet.css} "$extension/"

# A 300x200 gradient in the app's raw RGBA cache format.
images="$XDG_CACHE_HOME/just-whisper/images"
mkdir -p "$images" "$sandbox/docs"
image="$images/0123456789abcdef-300x200.rgba"
python3 -c '
import sys
w, h = 300, 200
sys.stdout.buffer.write(bytes(v for y in range(h) for x in range(w)
    for v in (40 + x * 200 // w, 90, 220 - y * 180 // h, 255)))' >"$image"
export JW_TEST_IMAGE="$image" JW_TEST_DIR="$sandbox/docs" JW_MEDIA_SHOT="${JW_MEDIA_SHOT:-}"

cat > "$extension/extension.js" <<'JS'
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import Shell from 'gi://Shell';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import {AssistantCard} from './card.js';

export default class MediaTest extends Extension {
    enable() {
        const card = new AssistantCard(() => {}, () => {}, () => {});
        const image = GLib.getenv('JW_TEST_IMAGE');
        const dir = GLib.getenv('JW_TEST_DIR');
        const url = 'https://example.com/kedi.jpg';
        const answer = `Klasör: \`${dir}\` ve [kaynak](https://example.org/sayfa) burada, [kaynak](https://example.net/iki).\n\n` +
            `![Uyuyan kedi](${url})\n\nSon satır.`;
        const turn = {id: 1, question: 'Kedi resmi göster', answer,
            images: [{url, state: 'loading', path: null, width: 0, height: 0}]};
        const show = () => card.update({visible: true, phase: 'ready', turns: [turn], activity: ''});
        const delay = ms => new Promise(resolve => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            resolve();
            return GLib.SOURCE_REMOVE;
        }));
        const at = (entry, text, last = false) => {
            // Stage coordinates of the middle of the first character of `text`.
            const clutterText = entry.label.clutter_text;
            const offset = last ? clutterText.text.lastIndexOf(text) : clutterText.text.indexOf(text);
            if (offset < 0)
                throw new Error(`"${text}" missing from ${clutterText.text}`);
            const bytes = new TextEncoder().encode(clutterText.text.slice(0, offset)).length;
            const rect = clutterText.get_layout().index_to_pos(bytes);
            const [x, y] = clutterText.get_transformed_position();
            return {get_coords: () => [x + (rect.x + rect.width / 2) / Pango.SCALE + 2,
                y + (rect.y + rect.height / 2) / Pango.SCALE]};
        };
        const run = async () => {
            show();
            await delay(400);
            const blocks = card._turnViews[0].blocks;
            const kinds = blocks.map(block => block.kind).join(',');
            if (kinds !== 'text,image,text')
                throw new Error(`Unexpected blocks ${kinds}`);
            const [text, picture] = blocks;
            if (!picture.status.visible || !picture.status.text.includes('yükleniyor'))
                throw new Error('No loading placeholder');
            const dirLink = card._linkAt(text, at(text, dir));
            const webLink = card._linkAt(text, at(text, 'kaynak'));
            const second = card._linkAt(text, at(text, 'kaynak', true));
            const plain = card._linkAt(text, at(text, 'Klasör'));
            if (dirLink !== dir || webLink !== 'https://example.org/sayfa' ||
                second !== 'https://example.net/iki' || plain !== null)
                throw new Error(`Link hits: ${dirLink}, ${webLink}, ${second}, ${plain}`);

            turn.images = [{url, state: 'ready', path: image, width: 300, height: 200}];
            show();
            await delay(600);
            const scale = card._turnViews[0].blocks[1];
            if (scale !== picture || !picture.picture.content || picture.status.visible)
                throw new Error('Image did not load');
            const scaleFactor = global.display.get_monitor_scale(0) || 1;
            if (Math.abs(picture.frame.width - 300 / scaleFactor) > 1.5)
                throw new Error(`Image width ${picture.frame.width}`);
            if (!picture.caption.text.includes('Uyuyan kedi') || !picture.caption.text.includes('example.com'))
                throw new Error(`Caption ${picture.caption.text}`);

            const shot = GLib.getenv('JW_MEDIA_SHOT');
            if (shot) {
                const stream = Gio.File.new_for_path(shot).replace(null, false, 0, null);
                await new Shell.Screenshot().screenshot(false, stream);
                stream.close(null);
            }

            // A broken image must not be retried as ready, and must say so.
            turn.images = [{url, state: 'failed', path: null, width: 0, height: 0}];
            show();
            if (!picture.status.visible || picture.picture.content)
                throw new Error('Failed image still shown');
            card.destroy();
            console.log('Card media OK');
        };
        run().catch(console.error).finally(() => global.context.terminate());
    }

    disable() {}
}
JS

log="$sandbox/shell.log"
if ! timeout -k 2 20 dbus-run-session -- gnome-shell --headless --wayland --no-x11 \
    --virtual-monitor 1366x768 --force-animations >"$log" 2>&1 ||
    ! grep -F 'Card media OK' "$log"; then
    cat "$log" >&2
    exit 1
fi
