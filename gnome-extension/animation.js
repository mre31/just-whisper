// Coordinates are logical pixels relative to the bottom centre of the panel.
import Cairo from 'cairo';
import Pango from 'gi://Pango';
import PangoCairo from 'gi://PangoCairo';

const WAVE_REACH = 132;
const WAVE_HALF_WIDTH = 74;
export const WIDTH = 2 * (WAVE_REACH + WAVE_HALF_WIDTH + 2);
export const HEIGHT = 96;
const BARS = 21;
const clamp = x => Math.max(0, Math.min(x, 1));
const mix = (a, b, t) => a + (b - a) * t;
function smooth(a, b, x) {
    const t = clamp((x - a) / (b - a));
    return t * t * (3 - 2 * t);
}

// The panel and the drop share a single outline up to the pinch point.
// Each row specifies progress, shoulder, neck, neck depth, radius, centre, bottom.
const DROP = [
    [0,    54, 30, 0,   11,  0,  0],
    [0.16, 88, 42, 5,   17, 10, 15],
    [0.31, 72, 19, 8,   21, 19, 35],
    [0.40, 46,  7, 8,   19, 26, 46],
    [0.46, 25,  0, 9,   18, 32, 53],
];

function bulge(cr, p) {
    const i = DROP.findIndex(row => row[0] >= p);
    const a = DROP[i - 1], b = DROP[i];
    const t = (p - a[0]) / (b[0] - a[0]);
    const [, edge, neck, y, r, cy, bottom] = a.map((v, j) => mix(v, b[j], t));
    // Match the tangents through both shoulders as the bulge narrows.
    const dx = Math.max(0, neck - r) * 0.45;
    const dy = (cy - y) * 0.28;
    const sx = dx * 0.85;
    const sy = Math.min((bottom - cy) * 0.55, (cy - y) * 0.55);
    const handle = (edge - neck) * 0.48;
    const shoulder = y - Math.min(y, dy * 1.4);
    cr.moveTo(-edge, 0);
    cr.curveTo(-edge + handle, 0, -neck - dx * 1.4, shoulder, -neck, y);
    cr.curveTo(-neck + dx, y + dy, -r - sx, cy - sy, -r, cy);
    cr.curveTo(-r + sx, cy + sy, -r * 0.5523, bottom, 0, bottom);
    cr.curveTo(r * 0.5523, bottom, r - sx, cy + sy, r, cy);
    cr.curveTo(r + sx, cy - sy, neck - dx, y + dy, neck, y);
    cr.curveTo(neck + dx * 1.4, shoulder, edge - handle, 0, edge, 0);
    cr.closePath();
}

const PINCH = 0.46;
const DROP_SECONDS = 0.24;
const SPREAD_SECONDS = 0.26;
const RISE = 0.20;
const ABSORB = 0.32;
const WAVE = 0.78;
const ARC = 0.55228475;

// After detachment the rim and centre move out of phase. Both settle
// at the same instant, when the outline reaches the full pill width.
function liquid(p, wide) {
    const t = (p - PINCH) / (1 - PINCH);
    const release = smooth(0, 0.28, t);
    const fall = 1 - (1 - clamp(t / 0.47)) ** 2;
    const cy = 32 + 12 * fall - 4 * smooth(0.47, 1, t);
    const span = 62 * wide * smooth(0, 1, t);
    const half = 18 + 6 * release + span;
    const rim = span * smooth(0, 9, span);
    const phase = Math.PI * t;
    const swell = Math.sin(phase) * Math.sin(2 * phase - 0.4) * smooth(4, 28, span);
    const ry = 21 + 3 * release - 3 * swell;
    const top = cy - ry - 2 * (1 - release);
    const bottom = cy + ry;
    const crest = top - 7 * swell;
    const base = bottom + 8 * swell;
    return {half, cy, rim, top, bottom, crest, base, release};
}

function drawLiquid(cr, {half, cy, rim, top, bottom, crest, base, release, contact = 0}) {
    if (release < 1) {
        const h = 9 * (1 - release), edge = 25 - 12 * release;
        cr.moveTo(-edge, 0);
        cr.curveTo(-edge * 0.52, 0, 0, 0, 0, h);
        cr.curveTo(0, 0, edge * 0.52, 0, edge, 0);
        cr.closePath();
        cr.fill();
    }

    // Start with the vertical tangent of the broken tip, finish with round caps.
    const cap = (half - rim) * ARC;
    // Once the drop touches the panel, spread its contact patch into the waves.
    const edge = mix(rim, half + 24, contact);
    const shoulder = mix(rim + cap * release, half + 6, contact);
    const slope = 6.44 * (1 - release);
    const side = (bottom - cy) * ARC;
    const lean = 9 * contact;
    cr.moveTo(0, crest);
    cr.curveTo(-edge * 0.44, crest, -edge * 0.56, top, -edge, top);
    cr.curveTo(-shoulder, top + slope, -half - lean, cy - side, -half, cy);
    cr.curveTo(-half + lean, cy + side, -rim - cap, bottom, -rim, bottom);
    cr.curveTo(-rim * 0.56, bottom, -rim * 0.44, base, 0, base);
    cr.curveTo(rim * 0.44, base, rim * 0.56, bottom, rim, bottom);
    cr.curveTo(rim + cap, bottom, half - lean, cy + side, half, cy);
    cr.curveTo(half + lean, cy - side, shoulder, top + slope, edge, top);
    cr.curveTo(edge * 0.56, top, edge * 0.44, crest, 0, crest);
    cr.closePath();
    cr.fill();
}

// A shallow swell travels along the panel, widening as it loses energy.
function impact(cr, t, rim) {
    if (t <= 0 || t >= 1)
        return;
    const travel = 1 - (1 - t) ** 2;
    const x = mix(rim, WAVE_REACH, travel);
    const height = 4.5 * smooth(0, 0.24, t) * (1 - smooth(0.24, 1, t));
    const width = mix(46, WAVE_HALF_WIDTH, travel);
    for (const sign of [-1, 1]) {
        const cx = sign * x;
        cr.moveTo(cx - width, 0);
        cr.curveTo(cx - width * 0.45, 0, cx - width * 0.4, height, cx, height);
        cr.curveTo(cx + width * 0.4, height, cx + width * 0.45, 0, cx + width, 0);
        cr.closePath();
        cr.fill();
    }
}

function returnToPanel(cr, seconds, shape) {
    const gap = shape ? Math.min(shape.crest, shape.top) : 0;
    const hit = RISE * (gap / 16) ** (1 / 1.6);
    const elapsed = seconds - hit;
    impact(cr, elapsed / WAVE, shape?.rim ?? 0);
    if (elapsed >= ABSORB)
        return false;
    if (elapsed < 0) {
        cr.translate(0, -16 * (seconds / RISE) ** 1.6);
    } else {
        // Keep the contact edge pinned to the panel as the body flattens.
        const t = elapsed / ABSORB;
        if (shape)
            shape.contact = smooth(0, 0.55, t);
        cr.scale(1 + 0.2 * smooth(0, 0.8, t), (1 - t) ** 1.45);
        cr.translate(0, -gap);
    }
    return true;
}

// Use the word position, not its spelling, to track the carousel. Revising
// the last hypothesis then changes the label without replaying earlier words.
class Carousel {
    opacity = 0;
    age = 0;
    items = [];
    focus = 0;
    take = null;

    set(take, offset, words) {
        if (!words.length)
            return;
        const end = offset + words.length - 1;
        const fresh = this.take !== take || this.opacity === 0;
        const previous = fresh ? [] : this.items;
        this.items = words.map((word, i) => {
            const index = offset + i;
            const old = previous.find(item => item.index === index);
            // A correction at the same position should not re-enter from the edge.
            const entering = i === words.length - 1 && words.length > 1;
            return old?.word === word ? old :
                {word, index, entry: old?.entry ?? (entering ? 0 : 1)};
        });
        if (fresh)
            this.focus = Math.max(offset, end - 1) - 0.55;
        else
            this.focus = Math.min(Math.max(offset, end - 1), Math.max(offset - 0.5, this.focus));
        this.take = take;
        this.age = 0;
    }

    advance(dt, state) {
        if (!this.items.length)
            return;
        this.age += dt;
        for (const item of this.items)
            item.entry = clamp(item.entry + dt / 0.18);
        const last = this.items.at(-1).index;
        // Keep the newest real word on the right even during pauses,
        // corrections and processing. Only another word moves it to centre.
        const target = Math.max(this.items[0].index, last - 1);
        const distance = Math.max(0, target - this.focus);
        this.focus += Math.min(distance, dt * (4.9 + distance * 1.6),
            distance * (1 - Math.exp(-dt * 19.6)));
        const hidden = state === 'hidden';
        const hiding = hidden || (state === 'recording' && this.age > 1.65);
        this.opacity = clamp(this.opacity + dt / (hiding ? (hidden ? -0.16 : -0.32) : 0.19));
        if (!this.opacity && hiding)
            this.items = [];
    }

    draw(cr, y, half, alpha) {
        if (!alpha || !this.items.length)
            return;
        const pad = 9;
        const maxWidth = 128;
        const pos = this.focus - this.items[0].index;
        const index = Math.max(0, Math.floor(pos));
        const here = this.items[index];
        const next = this.items[index + 1];
        for (const item of this.items) {
            if (!item.layout) {
                const layout = PangoCairo.create_layout(cr);
                const font = Pango.FontDescription.from_string('Adwaita Sans SemiBold');
                font.set_absolute_size(15 * Pango.SCALE);
                layout.set_font_description(font);
                layout.set_single_paragraph_mode(true);
                layout.set_width(maxWidth * Pango.SCALE);
                layout.set_ellipsize(Pango.EllipsizeMode.END);
                layout.set_text(item.word, -1);
                [item.fullWidth, item.height] = layout.get_pixel_size();
                item.limit = maxWidth;
                item.layout = layout;
            }
        }
        // Reserve a readable slice for each neighbour inside the 200 px lane.
        // Measure before placing the labels so a long word cannot push the
        // first letters of the next one into the transparent end of the mask.
        const centerWidth = Math.min(108, mix(here.fullWidth, next?.fullWidth ?? here.fullWidth, clamp(pos - index)));
        const sideWidth = 100 - pad - 3 - centerWidth / 2;
        let x = 0;
        for (const item of this.items) {
            const side = smooth(0, 1, Math.abs(item.index - this.focus));
            const available = mix(108, sideWidth, side);
            const limit = Math.min(maxWidth, Math.round(available / 0.80));
            if (item.limit !== limit) {
                item.layout.set_width(limit * Pango.SCALE);
                item.limit = limit;
            }
            [item.width] = item.layout.get_pixel_size();
            item.scale = Math.min(1, available / Math.max(1, item.width));
            const span = item.width * item.scale;
            item.center = x + span / 2;
            x += span + pad;
        }
        const origin = mix(here.center, next?.center ?? here.center + 65, pos - index);
        cr.save();
        cr.rectangle(-half, y - 14, half * 2, 28);
        cr.clip();
        for (const item of this.items) {
            const position = item.center - origin;
            const dx = mix(Math.max(half, position), position, 1 - (1 - item.entry) ** 2);
            if (Math.abs(dx) > half + item.width / 2)
                continue;
            const side = Math.min(1, Math.abs(dx) / half);
            const brightness = 1 - 0.60 * smooth(0, 1.18, Math.abs(item.index - this.focus));
            cr.save();
            // Derive opacity from the logical word position. XWayland can
            // offset Cairo gradient coordinates on HiDPI popup surfaces.
            const edge = 1 - smooth(0.58, 1.03, side);
            cr.setSourceRGBA(1, 1, 1, brightness * alpha * edge);
            cr.translate(dx, y - 3.5 * side ** 2);
            cr.scale(Math.min(item.scale, 1 - side ** 2 * 0.24), 1 - side * 0.15);
            cr.moveTo(-item.width / 2, -item.height / 2);
            PangoCairo.show_layout(cr, item.layout);
            cr.newPath();
            cr.restore();
        }
        cr.restore();
    }
}

export class Animation {
    progress = 0;
    returning = 0;
    state = 'hidden';
    assistant = false;
    wide = 1;
    levels = Array(BARS).fill(0);
    targets = Array(BARS).fill(0);
    carousel = new Carousel();

    words(id, offset, words) {
        if (this.state !== 'hidden')
            this.carousel.set(id, offset, words);
    }

    _pillShape() {
        const p = this.progress;
        if (p <= PINCH)
            return null;
        const row = smooth(0, 1, this.carousel.opacity) * smooth(0.75, 1, p);
        const shape = liquid(p, Math.max(row, smooth(0, 1, this.wide)));
        if (row) {
            shape.half += 26 * row;
            shape.rim += 15 * row;
            shape.cy += 11 * row;
            shape.bottom += 22 * row;
            shape.base += 22 * row;
        }
        return {shape, row};
    }

    pillMetrics() {
        const current = this._pillShape();
        if (!current)
            return null;
        const {shape} = current;
        const top = Math.min(shape.top, shape.crest);
        const bottom = Math.max(shape.bottom, shape.base);
        return {
            width: Math.max(48, shape.half * 2),
            height: Math.max(44, bottom - top),
            top,
        };
    }

    handoffToCard() {
        const metrics = this.pillMetrics();
        this.progress = 0;
        this.returning = 0;
        this.state = 'hidden';
        this.carousel = new Carousel();
        return metrics;
    }

    update(state, levels = []) {
        let normalized = state;
        if (state === 'assistant-recording') {
            normalized = 'recording';
            this.assistant = true;
        } else if (state === 'assistant-processing') {
            normalized = 'processing';
            this.assistant = true;
        } else if (state === 'recording' || state === 'processing') {
            this.assistant = false;
        }
        if (this.progress === 0 && normalized !== 'hidden') {
            this.wide = normalized === 'processing' ? 0 : 1;
            this.levels.fill(0);
        }
        if (normalized === 'recording' && this.state !== 'recording')
            this.carousel = new Carousel();
        this.state = normalized;
        if (normalized === 'recording')
            this.targets = this.targets.map((_, i) => clamp(Number(levels[i]) || 0));
    }

    advance(dt) {
        this.carousel.advance(dt, this.state);
        if (this.state === 'hidden') {
            // Freeze the current outline and raise it. Never replay the opening backwards.
            if (!this.progress)
                return;
            this.returning += dt;
            if (this.returning >= RISE + WAVE)
                this.progress = this.returning = 0;
        } else {
            if (this.returning >= RISE + ABSORB)
                this.progress = this.returning = 0;
            this.returning = Math.max(0, this.returning - dt * 2);
            // Split frames that span the pinch so both durations hold at any refresh rate.
            const dropRate = PINCH / DROP_SECONDS;
            const before = Math.min(dt, Math.max(0, PINCH - this.progress) / dropRate);
            this.progress = clamp(this.progress + before * dropRate +
                (dt - before) * (1 - PINCH) / SPREAD_SECONDS);
            this.wide = clamp(this.wide + dt / (this.state === 'processing' ? -0.32 : SPREAD_SECONDS));
        }
        // Match Just Whisper's 30% smoothing per 16 ms at any refresh rate.
        const response = 1 - Math.pow(0.7, dt / 0.016);
        this.levels = this.levels.map((v, i) => mix(v, this.targets[i], response));
    }

    draw(cr, seconds) {
        const p = this.progress;
        if (p === 0)
            return;
        cr.save();
        // The panel is outside the drawing surface, including in offscreen previews.
        cr.rectangle(0, 0, WIDTH, HEIGHT);
        cr.clip();
        cr.translate(WIDTH / 2, 0);
        cr.setSourceRGB(0, 0, 0);
        const row = smooth(0, 1, this.carousel.opacity) * smooth(0.75, 1, p);
        const shape = p > PINCH ? liquid(p, Math.max(row, smooth(0, 1, this.wide))) : null;
        if (shape && row) {
            // Grow the same black silhouette downwards; the wave stays in
            // its own upper lane, even while switching to the processing ring.
            shape.half += 26 * row;
            shape.rim += 15 * row;
            shape.cy += 11 * row;
            shape.bottom += 22 * row;
            shape.base += 22 * row;
        }
        if (this.returning > 0 && !returnToPanel(cr, this.returning, shape)) {
            cr.restore();
            return;
        }
        if (shape) {
            drawLiquid(cr, shape);
            if (p > 0.59) {
                shape.cy -= 14 * row;
                this.carousel.draw(cr, shape.cy + 28, shape.half - 12, smooth(0.24, 1, row));
                this._symbols(cr, shape, seconds);
            }
        } else {
            bulge(cr, p);
            cr.fill();
        }
        cr.restore();
    }

    _symbols(cr, {half, cy}, seconds) {
        const visible = 1 - smooth(RISE * 0.35, RISE, this.returning);
        if (!visible)
            return;
        cr.translate(0, cy);
        cr.scale(0.65 + 0.35 * visible, 0.65 + 0.35 * visible);
        cr.setLineWidth(2.5);
        cr.setLineCap(Cairo.LineCap.ROUND);
        const [r, g, b] = this.assistant ? [0.60, 0.78, 1.0] : [1, 1, 1];
        const wave = smooth(0.28, 0.92, this.wide);
        if (wave > 0) {
            const spacing = Math.min(1, (half - 17) / 60);
            for (let i = 0; i < BARS; i++) {
                const reveal = smooth(0.61, 0.78, this.progress - Math.abs(i - 10) * 0.01);
                const height = (3 + this.levels[i] * 25) * wave * reveal;
                const x = (i - 10) * 6 * spacing;
                cr.setSourceRGBA(r, g, b, reveal * wave * visible);
                cr.moveTo(x, -height / 2);
                cr.lineTo(x, height / 2);
                cr.stroke();
            }
        }
        const spin = (1 - smooth(0.12, 0.52, this.wide)) * smooth(0.59, 0.78, this.progress);
        if (spin > 0) {
            const angle = seconds * 4;
            cr.setSourceRGBA(r, g, b, spin * visible);
            cr.arc(0, 0, 9, angle, angle + 4.3 * spin);
            cr.stroke();
        }
    }
}
