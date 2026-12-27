# GNOME Wayland’de Just Whisper overlay’i

Just Whisper, kayıt kapsülünü bir GNOME Shell eklentisinde çizer. Rust/GTK4 uygulaması oturum D-Bus’ına kayıt durumunu ve ses seviyelerini gönderir. Eklenti `Main.uiGroup` içindeki çizim alanını GNOME saatinin altında gösterir. GNOME Wayland’de bu yaklaşım GTK layer-shell desteği gerektirmez. Kapsül tıklamaları yakalamaz ve klavye odağını almaz.

## Açılış ve kapanış akışı

1. Kayıt motoru `Event::Recording` ürettiğinde GTK ana döngüsü durumu `recording` olarak iletir. Sağ Alt veya asistan etkin olduğunda normal dikte kısa basışları ayıklamak için 160 ms bekleyebilir.
2. Eklenti ilk etkin `Update` sinyalinde çizim alanını konumlandırır, `show()` çağırır ve `Clutter.Timeline` başlatır. Birincil monitörde saat görünüyorsa saatin merkezi, aksi durumda monitörün yatay merkezi kullanılır. Çizim alanı üst panelin alt kenarından başlar. Boyutlar Shell’in tema ölçeğiyle çarpılır.
3. `Animation` her karede ilerler ve Cairo ile çizilir. Siyah kapsül panelin alt kenarından aşağı açılır. `processing` geldiğinde aynı kapsül daralır ve ses çubuklarının yerini işlem halkası alır.
4. `hidden` geldiğinde kapsül panele doğru yükselir, dalgaları çizer ve kapanır. Uygulamanın D-Bus adı kaybolduğunda veya üç saniye boyunca geçerli bir güncelleme gelmediğinde de kapanış başlar. Animasyon tamamlanınca `hide()` çağrılır ve zaman çizelgesi durur.

## D-Bus sözleşmesi

| Alan | Just Whisper |
| --- | --- |
| Uygulamanın sahiplendiği oturum adı | `io.github.justwhisper.App` |
| Sinyalin nesne yolu | `/io/github/justwhisper/App` |
| Arayüz | `io.github.justwhisper.Overlay` |
| Sinyal | `Update` |
| Parametreler | `(sad)` — durum (`s`) ve ses seviyesi dizisi (`ad`) |

Uygulama `Update` sinyalini oturum hattında yayınlar. Eklenti gönderen adına, nesne yoluna ve arayüze göre abone olur. Kayıt sırasında Just Whisper `0–1` aralığında 21 FFT bandı gönderir. Dizinin eksik elemanları çizimde sıfır kabul edilir, dolayısıyla mikrofonsuz bir gösterge için `[]` kullanabilirsin. Uygulama iş sürerken yaklaşık her 33 ms’de bir, boşta yaklaşık saniyede bir ve durum değiştiğinde ilk zamanlayıcı turunda güncelleme gönderir. **Konuşma göstergesi** kapalıysa `hidden` gönderir.

## Başka projeye taşıma

Örnek eklenti `example-overlay@local` kimliğini ve `io.github.example` D-Bus ad alanını kullanıyor. Projene uyarlarken uygulama kimliğini, eklenti UUID’sini ve aşağıdaki D-Bus sabitlerini iki tarafta birlikte değiştir. `gnome-extension/animation.js` dosyasını yeni eklentiye `extension.js` ile aynı dizine kopyala. Bu dosya kapsülün şekli, açılışı, ses çubukları, işlem halkası ve kapanış animasyonunu içerir.

### `metadata.json`

```json
{
    "uuid": "example-overlay@local",
    "name": "Example Overlay",
    "description": "Kayıt ve işlem göstergesi",
    "shell-version": ["48", "49", "50", "51"]
}
```

Sürüm listesi Just Whisper’ın mevcut `metadata.json` dosyasından alınmıştır. Kendi hedeflediğin GNOME Shell sürümlerine göre düzenle.

### `extension.js`

```js
import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import St from 'gi://St';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {Animation, WIDTH, HEIGHT} from './animation.js';

const APP = 'io.github.example.App';
const PATH = '/io/github/example/App';
const IFACE = 'io.github.example.Overlay';
const STATES = new Set(['hidden', 'recording', 'processing']);
const now = () => GLib.get_monotonic_time() / 1e6;

export default class ExampleOverlay extends Extension {
    enable() {
        this._animation = new Animation();
        this._area = new St.DrawingArea({reactive: false, can_focus: false, visible: false});
        this._area.connect('repaint', () => {
            const cr = this._area.get_context();
            try {
                const [width, height] = this._area.get_surface_size();
                cr.scale(width / WIDTH, height / HEIGHT);
                this._animation.draw(cr, this._previous - this._start);
            } finally {
                cr.$dispose();
            }
        });
        Main.uiGroup.add_child(this._area);
        Main.layoutManager.connectObject('monitors-changed', () => this._position(), this._area);
        Main.layoutManager.panelBox.connectObject('notify::height', () => this._position(), this._area);

        this._timeline = new Clutter.Timeline({actor: this._area, duration: 1000, repeat_count: -1});
        this._timeline.connect('new-frame', () => this._tick());
        this._subscription = Gio.DBus.session.signal_subscribe(
            APP, IFACE, 'Update', PATH, null, Gio.DBusSignalFlags.NONE,
            (_bus, _sender, _path, _iface, _signal, params) => {
                if (params.get_type_string() !== '(sad)')
                    return;
                const [state, levels] = params.deep_unpack();
                if (!STATES.has(state))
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
        this._watch = Gio.bus_watch_name(Gio.BusType.SESSION, APP, Gio.BusNameWatcherFlags.NONE,
            null, () => this._animation.update('hidden'));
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
        if (this._animation.state === 'hidden' && this._animation.progress === 0) {
            this._timeline.stop();
            this._area.hide();
            return;
        }
        this._area.queue_repaint();
    }

    disable() {
        Gio.DBus.session.signal_unsubscribe(this._subscription);
        Gio.bus_unwatch_name(this._watch);
        this._timeline.stop();
        this._area.destroy();
        this._timeline = this._area = this._animation = null;
    }
}
```

### Uygulamadan sinyal gönderme

Rust/GTK4 kullanıyorsan `gtk::Application` kimliğini `io.github.example.App` olarak ayarla ve uygulama D-Bus’a kaydolduktan sonra `app.dbus_connection()` üzerinden gönder. Aşağıdaki çağrıyı kayıt, işleme ve boşta durumlarına bağla. GTK4 dışında da aynı oturum adını sahiplenen herhangi bir D-Bus istemcisini kullanabilirsin.

```rust
use gtk::{glib, glib::variant::ToVariant, prelude::*};

fn send_overlay(app: &gtk::Application, state: &str, levels: &[f64]) -> Result<(), glib::Error> {
    if let Some(bus) = app.dbus_connection() {
        bus.emit_signal(
            None,
            "/io/github/example/App",
            "io.github.example.Overlay",
            "Update",
            Some(&(state, levels.to_vec()).to_variant()),
        )?;
    }
    Ok(())
}
```

### GNOME oturumunda deneme

Üç eklenti dosyasının bulunduğu dizinden kur ve etkinleştir. GNOME ilk kurulumda eklentiyi görmezse oturumu kapatıp yeniden aç.

```bash
extension="${XDG_DATA_HOME:-$HOME/.local/share}/gnome-shell/extensions/example-overlay@local"
install -d "$extension"
install -m644 metadata.json extension.js animation.js "$extension/"
gnome-extensions enable example-overlay@local
```

Aşağıdaki kodu `demo.js` olarak kaydet ve aynı GNOME oturumunda `gjs -m demo.js` ile çalıştır. Saatin altında iki saniye boyunca hareketli çubuklar, ardından bir saniye işlem halkası görürsün. Sonra kapsül panele geri döner.

```js
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const app = new Gio.Application({application_id: 'io.github.example.App'});
app.register(null);
if (app.get_is_remote())
    throw new Error('D-Bus adı zaten kullanılıyor');

const bus = app.get_dbus_connection();
const loop = new GLib.MainLoop(null, false);
const start = GLib.get_monotonic_time() / 1e6;

function send(state, levels = []) {
    bus.emit_signal(null, '/io/github/example/App', 'io.github.example.Overlay',
        'Update', new GLib.Variant('(sad)', [state, levels]));
}

GLib.timeout_add(GLib.PRIORITY_DEFAULT, 33, () => {
    const elapsed = GLib.get_monotonic_time() / 1e6 - start;
    if (elapsed < 2) {
        const levels = Array.from({length: 21}, (_, i) => 0.5 + 0.45 * Math.sin(9 * elapsed - i * 0.65));
        send('recording', levels);
    } else if (elapsed < 3) {
        send('processing');
    } else {
        send('hidden');
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1200, () => {
            loop.quit();
            return GLib.SOURCE_REMOVE;
        });
        return GLib.SOURCE_REMOVE;
    }
    return GLib.SOURCE_CONTINUE;
});
loop.run();
```

## Just Whisper’daki ek parçalar

- `assistant-recording` ve `assistant-processing` aynı `Update` sözleşmesini kullanır. Asistan kartı açıksa takip sorusunun göstergesi kartın içinde çizilir. `AssistantCard` sinyaliyle mevcut kapsül karta dönüşebilir.
- `Words` ile diktenin son yedi kelimesi, `AssistantCard` ile kart durumu doğrudan `io.github.justwhisper.Overlay` oturum adına gönderilir. Sadece kapsül için `Update` yeterlidir.
- Just Whisper geliştirme sırasında çalışma dosyalarını sürümlü bir dizine kurar ve `Reload` ile oturumu kapatmadan günceller. Bunun için [eklenti yükleyicisi](gnome-extension/extension.js) ve [yenileme betiği](scripts/reload-extension.sh) kullanılabilir.

## İlgili kaynaklar

[D-Bus kimlikleri](src/main.rs) · [Kayıt olayları](src/engine.rs) · [Uygulamadan sinyal gönderimi](src/ui.rs) · [Shell tarafı](gnome-extension/overlay.js) · [Cairo animasyonu](gnome-extension/animation.js)
