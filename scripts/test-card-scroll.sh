#!/usr/bin/env bash
# Run the card in an isolated GNOME Shell so Clutter performs real frame allocations.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/gnome-test-env.sh
cp gnome-extension/{card.js,markdown.js,metadata.json,stylesheet.css} "$extension/"

cat > "$extension/extension.js" <<'JS'
import GLib from 'gi://GLib';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import {AssistantCard} from './card.js';

export default class ScrollTest extends Extension {
    enable() {
        const decisions = [];
        const revoked = [];
        const card = new AssistantCard(() => {}, (id, approve) => decisions.push([id, approve]),
            id => revoked.push(id));
        const adj = card._vadjustment();
        const turns = [{id: 1, question: 'İlk soru', answer: 'Önceki uzun bir cevap. '.repeat(50)}];
        const show = phase => card.update({
            visible: true, phase, turns, activity: 'Düşünüyorum…', tools_approved: turns.length === 2,
        });
        let top = null;
        let manual = null;
        let frames = 0;
        let failure = null;
        const paintId = global.stage.connect('after-paint', () => {
            if (turns.length < 2 || card._compactPill)
                return;
            top ??= card._activeTurnTop();
            const expected = manual ?? top;
            if (card._inner.width !== card._targetWidth || top <= 0 ||
                card._activeTurnTop() !== top || Math.abs(adj.value - expected) > 0.5) {
                failure ??= `Frame ${frames}: width ${card._inner.width}, top ${card._activeTurnTop()}, ` +
                    `scroll ${adj.value}, expected ${expected}`;
            }
            frames++;
        });

        const delay = ms => new Promise(resolve => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            resolve();
            return GLib.SOURCE_REMOVE;
        }));
        const run = async () => {
            show('ready');
            await delay(500);
            for (const id of [2, 3]) {
                show('listening');
                await delay(450);
                show('transcribing');
                await delay(100);
                top = null;
                const turn = {id, question: 'Biraz daha detaylı açıklayabilir misin?', answer: ''};
                turns.push(turn);
                show('thinking');
                if (card._turnViews.at(-1).questionLabel.text !== turn.question)
                    throw new Error('Permission indicator changed the question');
                if (card._accessBtn.visible !== (id === 2) || card._accessOutline.visible !== (id === 2))
                    throw new Error('Incorrect tool permission indicator');
                await delay(60);
                for (let i = 0; i < 48; i++) {
                    turn.answer += 'Farklı kelimeler burada yer alsın, soru! ';
                    show('streaming');
                    if (id === 3 && i === 8) {
                        // User scroll after an update, before its pending anchor runs.
                        card._releaseAnchor();
                        manual = Math.round(adj.value / 2);
                        adj.value = manual;
                    }
                    await delay(30);
                }
                show('ready');
                await delay(250);
                if (id === 2) {
                    const outline = card._accessOutline;
                    if (outline.reactive || outline.width !== card._shell.width ||
                        outline.height !== card._shell.height)
                        throw new Error('Access outline must cover the card without blocking clicks');
                    card._setHoverControls(false, 0);
                    if (card._accessBtn.get_paint_opacity() !== 0 || !outline.visible)
                        throw new Error('Only the red outline should remain without hover');
                    card._setHoverControls(true, 0);
                    if (card._accessBtn.width < 14 || card._accessBtn.width > 60 ||
                        !card._accessBtn.get_paint_opacity() ||
                        card._accessBtn.get_parent() !== card._copyBtn.get_parent())
                        throw new Error('Key button must appear alongside the other hover controls');
                    card._accessBtn.emit('clicked', 1);
                    card._accessBtn.emit('clicked', 1);
                    if (JSON.stringify(revoked) !== '[2]')
                        throw new Error('Revoke must resolve only the current turn');
                }
            }
            global.stage.disconnect(paintId);
            const decide = async (id, button) => {
                card.update({visible: true, phase: 'ready', turns, approval_id: id});
                await delay(400);
                const bar = card._approvalBar;
                if (!bar.visible || bar.y < card._scrollStack.y + card._scrollStack.height ||
                    bar.y + bar.height > card._inner.height + 1 || button.width < 20)
                    throw new Error(`Consent bar clipped or hidden at ${bar.y} + ${bar.height}/${card._inner.height}`);
                button.emit('clicked', 1);
                button.emit('clicked', 1);
                show('listening');
                if (bar.visible)
                    throw new Error('Consent bar remained active during a follow-up');
            };
            await decide(10, card._approveBtn);
            await decide(11, card._rejectBtn);
            if (JSON.stringify(decisions) !== '[[10,true],[11,false]]')
                throw new Error(`Unexpected decisions: ${JSON.stringify(decisions)}`);
            card.update({visible: true, phase: 'thinking', turns, activity: 'Terminalde çalışıyor: ls'});
            if (!card._turnViews.at(-1).activityLabel.visible)
                throw new Error('A partial answer hid tool activity');
            card.destroy();
            if (failure || frames === 0)
                throw new Error(failure ?? 'No frames painted');
            console.log(`Card scroll OK (${frames} frames)`);
        };
        run().catch(console.error).finally(() => global.context.terminate());
    }

    disable() {}
}
JS

log="$sandbox/shell.log"
if ! timeout -k 2 20 dbus-run-session -- gnome-shell --headless --wayland --no-x11 \
    --virtual-monitor 1366x768 --force-animations >"$log" 2>&1 ||
    ! grep -F 'Card scroll OK' "$log"; then
    cat "$log" >&2
    exit 1
fi
