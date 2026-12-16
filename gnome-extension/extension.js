import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import St from 'gi://St';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const BUS = 'io.github.justwhisper.Overlay';
const RELOAD_XML = `<node>
    <interface name="${BUS}">
        <method name="Reload">
            <arg type="s" name="revision" direction="in"/>
        </method>
    </interface>
</node>`;

// GNOME caches this entry point for the session. Each runtime has a distinct
// directory so GJS also resolves its relative imports to fresh module URIs.
export default class JustWhisper extends Extension {
    async enable() {
        const revision = GLib.file_read_link(this.dir.get_child('current').get_path());
        await this._activate(revision);
        this._service = Gio.DBusExportedObject.wrapJSObject(RELOAD_XML, this);
        this._service.export(Gio.DBus.session, '/io/github/justwhisper/Overlay');
        this._owner = Gio.bus_own_name_on_connection(Gio.DBus.session, BUS,
            Gio.BusNameOwnerFlags.NONE, null, null);
    }

    async ReloadAsync([revision], invocation) {
        try {
            await this._activate(revision);
            invocation.return_value(null);
        } catch (error) {
            invocation.return_dbus_error(`${BUS}.ReloadFailed`, String(error));
        }
    }

    async _activate(revision) {
        if (!/^runtime-[a-f0-9]{64}$/.test(revision))
            throw new Error('Invalid Just Whisper revision');
        if (this._pending)
            throw new Error('Reload already in progress');
        if (revision === this._active?.revision)
            return;

        const dir = this.dir.get_child(revision);
        this._pending = dir;
        try {
            const {default: Overlay} = await import(dir.get_child('overlay.js').get_uri());
            if (this._pending !== dir)
                throw new Error('Extension disabled during reload');

            const theme = St.ThemeContext.get_for_stage(global.stage).get_theme();
            const css = dir.get_child('stylesheet.css');
            const overlay = new Overlay();
            theme.load_stylesheet(css);
            try {
                // Keep the old actors and subscriptions intact until the new
                // ones are ready. No event loop turn occurs during the swap.
                overlay.enable(this._active?.overlay.cardState);
            } catch (error) {
                theme.unload_stylesheet(css);
                overlay.disable();
                throw error;
            }
            this._deactivate();
            this._active = {revision, overlay, css};
        } finally {
            if (this._pending === dir)
                this._pending = null;
        }
    }

    _deactivate() {
        if (!this._active)
            return;
        this._active.overlay.disable();
        St.ThemeContext.get_for_stage(global.stage).get_theme().unload_stylesheet(this._active.css);
        this._active = null;
    }

    disable() {
        this._pending = null;
        this._service?.unexport();
        this._service = null;
        if (this._owner)
            Gio.bus_unown_name(this._owner);
        this._owner = 0;
        this._deactivate();
    }
}
