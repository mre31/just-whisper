import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import St from 'gi://St';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {Animation, WIDTH, HEIGHT} from './animation.js';
import {AssistantCard} from './card.js';

const APP = 'io.github.justwhisper.App';
const PATH = '/io/github/justwhisper/App';
const IFACE = 'io.github.justwhisper.Overlay';
const now = () => GLib.get_monotonic_time() / 1e6;

export default class Overlay {
    enable(cardState = null) {
        this.cardState = cardState;
        this._animation = new Animation();
        this._card = new AssistantCard(() => {
            this.cardState = null;
            Gio.DBus.session.emit_signal(APP, PATH, IFACE, 'AssistantDismissed', null);
        }, (id, approve) => {
            Gio.DBus.session.emit_signal(APP, PATH, IFACE, 'AssistantDecision',
                new GLib.Variant('(tb)', [id, approve]));
        }, id => {
            Gio.DBus.session.emit_signal(APP, PATH, IFACE, 'AssistantRevoke',
                new GLib.Variant('(t)', [id]));
        });
        this._area = new St.DrawingArea({
            reactive: false, can_focus: false, visible: false,
        });
        this._area.connect('repaint', () => this._paint());
        // A non-reactive actor needs no input region or keyboard grab.
        Main.uiGroup.add_child(this._area);
        Main.layoutManager.connectObject('monitors-changed', () => this._position(), this._area);
        Main.layoutManager.panelBox.connectObject('notify::height', () => this._position(), this._area);
        this._timeline = new Clutter.Timeline({
            actor: this._area, duration: 1000, repeat_count: -1,
        });
        this._timeline.connect('new-frame', () => this._tick());

        if (cardState)
            this._card.update(cardState);

        this._words = Gio.DBus.session.signal_subscribe(
            APP, IFACE, 'Words', PATH, null, Gio.DBusSignalFlags.NONE,
            (_bus, _sender, _path, _iface, _signal, params) =>
                this._animation.words(...params.deep_unpack()));
        this._assistantCard = Gio.DBus.session.signal_subscribe(
            APP, IFACE, 'AssistantCard', PATH, null, Gio.DBusSignalFlags.NONE,
            (_bus, _sender, _path, _iface, _signal, params) => {
                try {
                    const [json] = params.deep_unpack();
                    const state = JSON.parse(json);
                    this.cardState = state.visible ? state : null;
                    if (state.visible && !this._card.isVisible) {
                        // Seamless pixel-for-pixel morph from the live pill into the expanding card.
                        const metrics = this._area.visible
                            ? this._animation.handoffToCard()
                            : null;
                        if (metrics) {
                            this._timeline.stop();
                            this._area.hide();
                        }
                        this._card.update(state, metrics);
                    } else {
                        this._card.update(state);
                    }
                } catch {
                    // Ignore malformed payloads.
                }
            });
        this._subscription = Gio.DBus.session.signal_subscribe(
            APP, IFACE, 'Update', PATH, null, Gio.DBusSignalFlags.NONE,
            (_connection, _sender, _path, _interface, _signal, parameters) => {
                const [state, levels] = parameters.deep_unpack();
                if (!['hidden', 'recording', 'processing', 'assistant-recording', 'assistant-processing'].includes(state))
                    return;
                // When the card is already open, follow-up listening morphs the card itself
                // into the 172x48 AI voice pill instead of dropping a second pill above it.
                if (this._card.isVisible && (state === 'assistant-recording' || state === 'assistant-processing')) {
                    this._card.setDictationPush(false);
                    this._card.setWaveLevels(state === 'assistant-recording', levels);
                    return;
                }
                if (this._card.isVisible && (state === 'recording' || state === 'processing')) {
                    // Normal dictation triggered while the assistant card is open:
                    // glide the card downward so the dictation pill appears cleanly above it.
                    this._card.setWaveLevels(false);
                    this._card.setDictationPush(true);
                } else if (state === 'hidden') {
                    // Wait until the dictation pill lifts to the top panel before pulling the card back up
                    // so the two silhouettes never collide mid-return.
                    if (!this._area.visible || this._animation.progress === 0)
                        this._card.setDictationPush(false);
                    if (this._card.isVisible) {
                        this._card.setWaveLevels(false);
                        if (this._animation.state === 'hidden' && !this._area.visible)
                            return;
                    }
                }
                this._lastUpdate = now();
                this._animation.update(state, levels);
                if (state !== 'hidden' && !this._area.visible) {
                    this._position();
                    this._start = this._previous = this._lastUpdate;
                    this._area.show();
                    this._timeline.start();
                }
            });
        this._watch = Gio.bus_watch_name(Gio.BusType.SESSION, APP,
            Gio.BusNameWatcherFlags.NONE, () => {}, () => {
                this._animation.update('hidden');
                this.cardState = null;
                this._card.hideImmediate();
            });
    }

    _position() {
        const monitor = Main.layoutManager.primaryMonitor;
        if (!monitor)
            return;
        const scale = St.ThemeContext.get_for_stage(global.stage).scale_factor;
        const clock = Main.panel.statusArea.dateMenu?.label_actor;
        const center = clock?.mapped
            ? clock.get_transformed_position()[0] + clock.get_transformed_size()[0] / 2
            : monitor.x + monitor.width / 2;
        const panel = Main.layoutManager.panelBox;
        const bottom = panel.visible ? panel.y + panel.height : monitor.y;
        this._area.set_size(WIDTH * scale, HEIGHT * scale);
        this._area.set_position(Math.round(center - WIDTH * scale / 2), Math.ceil(bottom));
    }

    _tick() {
        const time = now();
        if (time - this._lastUpdate > 3)
            this._animation.update('hidden');
        this._animation.advance(Math.min(0.033, time - this._previous));
        this._previous = time;
        // Release dictation push once the returning dictation pill reaches panel contact.
        if (this._animation.state === 'hidden'
            && (this._animation.returning >= 0.18 || this._animation.progress === 0)) {
            this._card.setDictationPush(false);
        }
        if (this._animation.state === 'hidden' && this._animation.progress === 0) {
            this._timeline.stop();
            this._area.hide();
            return;
        }
        this._area.queue_repaint();
    }

    _paint() {
        const cr = this._area.get_context();
        try {
            const [width, height] = this._area.get_surface_size();
            cr.scale(width / WIDTH, height / HEIGHT);
            this._animation.draw(cr, this._previous - this._start);
        } finally {
            cr.$dispose();
        }
    }

    disable() {
        // Also handles a partially initialized replacement if enable() failed.
        for (const id of [this._assistantCard, this._words, this._subscription]) {
            if (id)
                Gio.DBus.session.signal_unsubscribe(id);
        }
        if (this._watch)
            Gio.bus_unwatch_name(this._watch);
        this._timeline?.stop();
        this._card?.destroy();
        this._area?.destroy();
        this.cardState = null;
    }
}
