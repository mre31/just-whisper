// Run with gjs -m scripts/test-overlay.js. No desktop or microphone needed.
import Cairo from 'cairo';
import Gdk from 'gi://Gdk?version=3.0';
import Gtk from 'gi://Gtk?version=3.0';
import {Animation, WIDTH, HEIGHT} from '../gnome-extension/animation.js';

function check(condition, description) {
    if (!condition)
        throw new Error(description);
}

const animation = new Animation();
const surface = new Cairo.ImageSurface(Cairo.Format.ARGB32, WIDTH, HEIGHT + 12);
const cr = new Cairo.Context(surface);
let seconds = 0;

function advance(frames) {
    for (let i = 0; i < frames; i++) {
        seconds += 1 / 100;
        animation.advance(1 / 100);
        cr.setOperator(Cairo.Operator.CLEAR);
        cr.paint();
        cr.setOperator(Cairo.Operator.OVER);
        cr.save();
        cr.translate(0, 12);
        animation.draw(cr, seconds);
        cr.restore();
        const panel = Gdk.pixbuf_get_from_surface(surface, 0, 0, WIDTH, 12);
        check(!panel.get_pixels().some(v => v !== 0), 'Drawing crossed the panel edge');
    }
}

function pixel(x, y) {
    return Gdk.pixbuf_get_from_surface(surface, WIDTH / 2 + x, 12 + y, 1, 1).get_pixels();
}

animation.update('recording', Array(21).fill(0.75));
advance(9);
check(pixel(-75, 0)[3] > 0 && pixel(75, 0)[3] > 0, 'Opening swell too narrow');
check(pixel(0, 14)[3] > 0, 'Opening swell too shallow');
advance(14);
check(pixel(0, 0)[3] > 0, 'Drop detached too soon');
advance(9);
check(pixel(0, 6)[3] === 0 && pixel(0, 40)[3] === 255, 'Drop did not detach');
advance(5);
check(pixel(-50, 40)[3] === 255 && pixel(50, 40)[3] === 255, 'Pill spread too slowly');
advance(12);
check(animation.progress < 1, 'Pill settled before the liquid spread finished');
advance(2);
check(animation.progress === 1, 'Pill did not settle within 510 ms');
check(pixel(82, 40).join() === '0,0,0,255', 'Pill must be opaque black');
check(pixel(87, 40)[3] === 0, 'Unexpected outline');
check(pixel(60, 40)[0] > 200, 'Missing outer audio bar');
animation.update('processing');
advance(35);
check(pixel(25, 40)[3] === 0 && pixel(0, 40)[3] === 255, 'Pill did not shrink');
animation.update('hidden');
advance(16);
check(pixel(0, 0)[3] === 0, 'Panel must stay flat before contact');
advance(24);
check(pixel(-50, 1)[3] > 0 && pixel(50, 1)[3] > 0, 'Missing impact waves');
advance(22);
check(pixel(-144, 0)[3] > 0 && pixel(144, 0)[3] > 0, 'Ripples did not travel far enough');
advance(38);
check(animation.progress === 0, 'Animation did not stop');
// A new recording can arrive before a processing or return animation ends.
for (const gap of [0, 8, 31, 65]) {
    animation.update('processing');
    advance(90);
    if (gap) {
        animation.update('hidden');
        advance(gap);
    }
    animation.update('recording', Array(21).fill(0.75));
    advance(27);
    check(animation.wide === 1, 'Pill reopened too slowly after processing');
    advance(63);
    check(pixel(60, 40)[0] > 200, 'Processing ring did not return to a waveform');
}
animation.update('hidden');
advance(100);
check(animation.progress === 0, 'Repeated takes left the overlay running');
animation.update('recording', Array(21).fill(0.45));
advance(55);
animation.words(1, 0, ['Bugün', 'hava', 'güzel']);
advance(23);
check(animation.carousel.focus > 0.9 && animation.carousel.focus < 1.1, 'Middle word not centered');
check(pixel(0, 82)[3] === 255, 'Missing integrated lower lane');
check(pixel(0, 90)[3] === 0, 'Carousel crossed pill bottom');
const focus = animation.carousel.focus;
animation.words(1, 0, ['Bugün', 'hava', 'güneşli']);
check(animation.carousel.focus === focus, 'Revision replayed earlier words');
advance(125);
check(Math.abs(animation.carousel.focus - 1) < 0.01, 'Preview disappeared between updates');
animation.words(1, 0, ['Bugün', 'hava', 'güneşli', 've']);
advance(10);
check(animation.carousel.focus > 1.35 && animation.carousel.focus < 1.8,
    'The next word should glide in from the right');
advance(40);
check(Math.abs(animation.carousel.focus - 2) < 0.01, 'Missing preview on the right');
animation.words(1, 1, ['hava', 'güneşli', 've', 'ılık']);
advance(55);
check(Math.abs(animation.carousel.focus - 3) < 0.01, 'Rolling window skipped the preview');
animation.update('processing');
advance(35);
check(Math.abs(animation.carousel.focus - 3) < 0.01, 'Release consumed the right word');
check(pixel(94, 47)[3] === 255, 'Processing clipped the words');
animation.update('recording');
advance(30);
check(animation.carousel.items.length === 0, 'New take retained old words');
animation.words(2, 0, ['Iğdır’da', 'ışık', '🌙']);
advance(149);
check(Math.abs(animation.carousel.focus - 1) < 0.01, 'Pause consumed the right word');
advance(61);
check(animation.carousel.items.length === 0 && pixel(0, 82)[3] === 0, 'Words did not fade after a pause');
animation.words(3, 0, ['Burada', 'gözükmüyor', 'ama.']);
advance(40);
animation.update('processing');
advance(220);
function brightest(from, to) {
    const row = Gdk.pixbuf_get_from_surface(surface, WIDTH / 2 + from, 12 + 54, to - from, 23);
    return row.get_pixels().reduce((max, value, i) => i % 4 === 0 ? Math.max(value, max) : max, 0);
}
check(brightest(-15, 15) > 220, 'Center word lost full opacity');
check(brightest(55, 95) > 45, 'No visible word to the right during processing');
animation.words(3, 0, ['Yarın', 'gerçekleşmesini', 'bekliyoruz.']);
advance(45);
check(brightest(60, 94) > 45, 'Long label pushed the next word offscreen');
animation.words(3, 0, ['Bugün', 'hava']);
advance(40);
check(animation.carousel.focus === 0 && brightest(32, 90) > 45, 'Shorter draft lost the right word');
animation.update('hidden');
animation.words(2, 0, ['late']);
advance(100);
check(animation.carousel.items.length === 0, 'Late transcript reopened hidden pill');
animation.update('assistant-recording', Array(21).fill(0.75));
advance(55);
check(animation.assistant && animation.state === 'recording', 'Assistant recording did not activate');
check(pixel(60, 40)[2] > pixel(60, 40)[0], 'Assistant waveform should carry cool blue tint');
animation.update('assistant-processing');
advance(35);
check(animation.assistant && animation.state === 'processing', 'Assistant processing lost mode');
animation.update('recording', Array(21).fill(0.75));
advance(30);
check(!animation.assistant, 'Normal dictation did not clear assistant tint');
animation.update('hidden');
advance(100);
cr.$dispose();

// With GDK_SCALE=2 and XWayland, exercise the actual GTK popup surface.
// Realize without showing the window. An ordinary ImageSurface misses
// device-scale offsets in Cairo gradients used when rendering Pango text.
if (ARGV.includes('--hidpi')) {
    Gdk.set_allowed_backends('x11');
    Gtk.init(null);
    const popup = new Gtk.Window({type: Gtk.WindowType.POPUP, decorated: false, app_paintable: true});
    popup.set_visual(popup.get_screen().get_rgba_visual());
    popup.set_size_request(WIDTH, HEIGHT);
    popup.realize();
    check(popup.get_scale_factor() === 2, 'Use GDK_SCALE=2 to test scaled rendering');
    const native = popup.get_window().create_similar_surface(Cairo.Content.COLOR_ALPHA, WIDTH, HEIGHT);
    const ctx = new Cairo.Context(native);
    const sample = new Animation();
    sample.update('recording');
    sample.advance(0.55);
    sample.words(1, 0, ['Evet,', 'şu', 'an', 'gözüküyor.']);
    for (const phase of ['recording', 'processing']) {
        sample.update(phase);
        sample.advance(0.5);
        ctx.setOperator(Cairo.Operator.CLEAR);
        ctx.paint();
        ctx.setOperator(Cairo.Operator.OVER);
        sample.draw(ctx, 1);
        const band = Gdk.pixbuf_get_from_surface(native, 0, 0, WIDTH, HEIGHT);
        const peak = (left, right) => {
            let max = 0;
            const pixels = band.get_pixels();
            for (let y = 54; y < 77; y++)
                for (let x = WIDTH / 2 + left; x < WIDTH / 2 + right; x++)
                    max = Math.max(max, pixels[y * band.rowstride + x * band.n_channels]);
            return max;
        };
        check(peak(-8, 8) > 205, phase + ' center lost opacity at 2x');
        check(peak(20, 70) > 60, phase + ' right word missing at 2x');
    }
    ctx.$dispose();
    popup.destroy();
}
print('Overlay OK');
