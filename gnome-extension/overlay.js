import Clutter from 'gi://Clutter';
import Cogl from 'gi://Cogl';
import GdkPixbuf from 'gi://GdkPixbuf';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import Shell from 'gi://Shell';
import St from 'gi://St';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {Animation, WIDTH, HEIGHT} from './animation.js';
import {AssistantCard, SHOT_WIDTH} from './card.js';

const APP = 'io.github.justwhisper.App';
const PATH = '/io/github/justwhisper/App';
const IFACE = 'io.github.justwhisper.Overlay';
const SCREEN_PATH = '/io/github/justwhisper/Screen';
const SCREEN_IFACE = 'io.github.justwhisper.Screen';
const SCREEN_XML = `<node>
    <interface name="${SCREEN_IFACE}">
        <method name="Capture">
            <arg type="t" name="turn" direction="in"/>
            <arg type="ay" name="image" direction="out"/>
            <arg type="s" name="mime" direction="out"/>
        </method>
    </interface>
</node>`;
// Enough for small UI text, and well inside AGY's per-request media limit.
const MAX_SHOT_EDGE = 2560;
const now = () => GLib.get_monotonic_time() / 1e6;
const MIC_NOTICE_STYLE = 'padding: 6px 12px; border-radius: 10px;';
const MIC_NOTICE_READY = `${MIC_NOTICE_STYLE} background-color: rgba(16, 16, 20, 0.95); color: white;`;
const MIC_NOTICE_WARNING = `${MIC_NOTICE_STYLE} background-color: #402113; color: #fff4dc; border: 1px solid #ec9b54;`;

Gio._promisify(Shell.Screenshot.prototype, 'screenshot_stage_to_content');
Gio._promisify(Shell.Screenshot, 'composite_to_stream');

function imageContent(pixbuf) {
    const content = St.ImageContent.new_with_preferred_size(pixbuf.width, pixbuf.height);
    const format = pixbuf.has_alpha ? Cogl.PixelFormat.RGBA_8888 : Cogl.PixelFormat.RGB_888;
    const args = [pixbuf.read_pixel_bytes(), format, pixbuf.width, pixbuf.height, pixbuf.rowstride];
    try {
        content.set_bytes(global.stage.context.get_backend().get_cogl_context(), ...args);
    } catch {
        // GNOME 48 takes no Cogl context.
        content.set_bytes(...args);
    }
    return content;
}

function encode(pixbuf, png) {
    const edge = Math.max(pixbuf.width, pixbuf.height);
    const fit = edge > MAX_SHOT_EDGE ? MAX_SHOT_EDGE / edge : 1;
    try {
        // GdkPixbuf 2.44 (glycin) writes a pixbuf with alpha as a greyscale
        // JPEG. Flatten onto an opaque RGB pixbuf while scaling.
        const width = Math.max(1, Math.round(pixbuf.width * fit));
        const height = Math.max(1, Math.round(pixbuf.height * fit));
        const flat = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, false, 8, width, height);
        flat.fill(0x000000ff);
        pixbuf.composite(flat, 0, 0, width, height, 0, 0, width / pixbuf.width,
            height / pixbuf.height, GdkPixbuf.InterpType.BILINEAR, 255);
        const [ok, data] = flat.save_to_bufferv('jpeg', ['quality'], ['88']);
        if (ok && data?.length)
            return [new GLib.Bytes(data), 'image/jpeg'];
    } catch (error) {
        logError(error, 'Just Whisper: JPEG encoding failed');
    }
    return [png, 'image/png'];
}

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
        this._micProtection = new St.Label({
            reactive: false, can_focus: false, visible: false,
            style: MIC_NOTICE_READY,
        });
        const micText = this._micProtection.get_clutter_text();
        micText.set_line_wrap(true);
        micText.set_line_wrap_mode(Pango.WrapMode.WORD_CHAR);
        Main.uiGroup.add_child(this._micProtection);
        Main.layoutManager.connectObject('monitors-changed', () => this._position(), this._area);
        Main.layoutManager.panelBox.connectObject('notify::height', () => this._position(), this._area);
        this._timeline = new Clutter.Timeline({
            actor: this._area, duration: 1000, repeat_count: -1,
        });
        this._timeline.connect('new-frame', () => this._tick());

        if (cardState)
            this._card.update(cardState);

        // The loader enables a reloaded overlay before it disables the old
        // one. Export once the old object has left the bus.
        this._screen = Gio.DBusExportedObject.wrapJSObject(SCREEN_XML, this);
        this._exportId = GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
            this._exportId = 0;
            try {
                this._screen.export(Gio.DBus.session, SCREEN_PATH);
                this._exported = true;
            } catch (error) {
                logError(error, 'Just Whisper: screen service unavailable');
            }
            return GLib.SOURCE_REMOVE;
        });

        this._words = Gio.DBus.session.signal_subscribe(
            APP, IFACE, 'Words', PATH, null, Gio.DBusSignalFlags.NONE,
            (_bus, _sender, _path, _iface, _signal, params) =>
                this._animation.words(...params.deep_unpack()));
        this._micStatus = Gio.DBus.session.signal_subscribe(
            APP, IFACE, 'MicProtection', PATH, null, Gio.DBusSignalFlags.NONE,
            (_bus, _sender, _path, _iface, _signal, params) => {
                const [message, warning] = params.deep_unpack();
                if (!message) {
                    this._micProtection.hide();
                    return;
                }
                this._micProtection.text = message;
                this._micProtection.set_style(warning ? MIC_NOTICE_WARNING : MIC_NOTICE_READY);
                this._micProtection.show();
                this._position();
            });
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
            Gio.BusNameWatcherFlags.NONE, (_connection, _name, owner) => {
                this._appOwner = owner;
            }, () => {
                this._appOwner = null;
                this._micProtection.hide();
                this._animation.update('hidden');
                this.cardState = null;
                this._card.hideImmediate();
            });
    }

    // Screenshots are served only to the running app, and every capture
    // flies visibly into the card, so the user always sees one being taken.
    async CaptureAsync([turn], invocation) {
        if (!this._appOwner || invocation.get_sender() !== this._appOwner) {
            invocation.return_dbus_error(`${SCREEN_IFACE}.AccessDenied`,
                'Only Just Whisper can request a screenshot');
            return;
        }
        if (this._capturing) {
            invocation.return_dbus_error(`${SCREEN_IFACE}.Busy`,
                'A screenshot is already being taken');
            return;
        }
        this._capturing = true;
        try {
            const [bytes, mime] = await this._capture(Number(turn));
            invocation.return_value(GLib.Variant.new_tuple([
                GLib.Variant.new_from_bytes(new GLib.VariantType('ay'), bytes, true),
                GLib.Variant.new_string(mime),
            ]));
        } catch (error) {
            invocation.return_dbus_error(`${SCREEN_IFACE}.Failed`, String(error?.message ?? error));
        } finally {
            this._capturing = false;
        }
    }

    async _capture(turn) {
        const display = global.display;
        let index = display.focus_window?.get_monitor() ?? -1;
        if (index < 0)
            index = display.get_current_monitor();
        const monitor = Main.layoutManager.monitors[index] ?? Main.layoutManager.primaryMonitor;
        if (!monitor)
            throw new Error('No monitor to capture');
        const rect = {x: monitor.x, y: monitor.y, width: monitor.width, height: monitor.height};

        // The stage is painted synchronously during this call. Leave our own
        // pill and card out of it without touching their animations or hover.
        const shooter = new Shell.Screenshot();
        const ours = [this._area, this._micProtection, ...this._card.captureActors()].filter(Boolean);
        ours.forEach(actor => actor.set_opacity_override(0));
        let pending;
        try {
            pending = shooter.screenshot_stage_to_content();
        } finally {
            ours.forEach(actor => actor.set_opacity_override(-1));
        }
        const [content, scale] = await pending;
        this._card.flyScreenshot(turn, content, rect);

        const stream = Gio.MemoryOutputStream.new_resizable();
        const pixbuf = await Shell.Screenshot.composite_to_stream(content.get_texture(),
            rect.x * scale, rect.y * scale, rect.width * scale, rect.height * scale,
            scale, null, 0, 0, 1, stream);
        stream.close(null);

        try {
            const ui = St.ThemeContext.get_for_stage(global.stage).scale_factor;
            const width = Math.max(1, Math.round(SHOT_WIDTH * ui * 2));
            const height = Math.max(1, Math.round(width * pixbuf.height / pixbuf.width));
            this._card.setShotThumbnail(turn,
                imageContent(pixbuf.scale_simple(width, height, GdkPixbuf.InterpType.BILINEAR)));
        } catch (error) {
            logError(error, 'Just Whisper: screenshot thumbnail failed');
        }
        return encode(pixbuf, stream.steal_as_bytes());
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
        if (this._micProtection.visible) {
            const margin = 8 * scale;
            const laneStart = center + 96 * scale;
            const edge = monitor.x + monitor.width - margin;
            this._micProtection.set_width(-1);
            const [, natural] = this._micProtection.get_preferred_width(-1);
            const lane = edge - laneStart;
            // Alongside the capsule when there is room; on small monitors
            // move to the bottom-right rather than sliding across the capsule.
            const alongside = lane >= Math.min(natural, 200 * scale);
            const width = Math.max(1, Math.floor(Math.min(natural, alongside ? lane : monitor.width - 2 * margin)));
            this._micProtection.set_width(width);
            const [, height] = this._micProtection.get_preferred_height(width);
            const y = alongside ? bottom + margin : monitor.y + monitor.height - height - margin;
            this._micProtection.set_position(Math.round(edge - width), Math.ceil(Math.max(monitor.y, y)));
        }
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
        if (this._exportId)
            GLib.source_remove(this._exportId);
        this._exportId = 0;
        if (this._exported)
            this._screen.unexport();
        this._exported = false;
        this._screen = null;
        // Also handles a partially initialized replacement if enable() failed.
        for (const id of [this._assistantCard, this._words, this._subscription, this._micStatus]) {
            if (id)
                Gio.DBus.session.signal_unsubscribe(id);
        }
        if (this._watch)
            Gio.bus_unwatch_name(this._watch);
        this._timeline?.stop();
        this._card?.destroy();
        this._area?.destroy();
        this._micProtection?.destroy();
        this.cardState = null;
    }
}
