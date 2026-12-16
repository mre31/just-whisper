import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import St from 'gi://St';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {Animation, WIDTH, HEIGHT} from './animation.js';

const APP = 'io.github.justwhisper.App';
const PATH = '/io/github/justwhisper/App';
const IFACE = 'io.github.justwhisper.Overlay';
const now = () => GLib.get_monotonic_time() / 1e6;

export default class JustWhisperOverlay extends Extension {
    enable() {
        this._animation = new Animation();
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

        this._owner = Gio.bus_own_name_on_connection(Gio.DBus.session, IFACE,
            Gio.BusNameOwnerFlags.NONE, null, null);
        this._words = Gio.DBus.session.signal_subscribe(
            APP, IFACE, 'Words', PATH, null, Gio.DBusSignalFlags.NONE,
            (_bus, _sender, _path, _iface, _signal, params) =>
                this._animation.words(...params.deep_unpack()));
        this._subscription = Gio.DBus.session.signal_subscribe(
            APP, IFACE, 'Update', PATH, null, Gio.DBusSignalFlags.NONE,
            (_connection, _sender, _path, _interface, _signal, parameters) => {
                const [state, levels] = parameters.deep_unpack();
                if (!['hidden', 'recording', 'processing'].includes(state))
                    return;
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
            Gio.BusNameWatcherFlags.NONE, () => {}, () => this._animation.update('hidden'));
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
        this._animation.advance(Math.min(0.05, time - this._previous));
        this._previous = time;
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
        Gio.DBus.session.signal_unsubscribe(this._words);
        Gio.bus_unown_name(this._owner);
        Gio.DBus.session.signal_unsubscribe(this._subscription);
        Gio.bus_unwatch_name(this._watch);
        this._timeline.stop();
        this._timeline = null;
        this._area.destroy();
        this._area = this._animation = null;
    }
}
