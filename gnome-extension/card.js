import Cairo from 'cairo';
import Clutter from 'gi://Clutter';
import Cogl from 'gi://Cogl';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import St from 'gi://St';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {highlightCode, languageName, parseAnswer, renderMarkdown} from './markdown.js';

const PILL_WIDTH = 172;
const PILL_HEIGHT = 48;
const PILL_TOP = 16;
const DICTATION_PUSH_TOP = 94;
const CARD_WIDTH = 484;
const CARD_SIDE_PAD = 20;
const BARS = 21;
const RADIUS = 24;
const ARC = 0.55228475;
const LIFT_SECONDS = 0.15;
const BIG_WAVE_SECONDS = 0.92;
const WAVE_MARGIN = 304;
const TOP_MIST_HEIGHT = 22;
const BOTTOM_MIST_HEIGHT = 38;
const BOTTOM_PAD = 22;
const TURN_DIVIDER_PAD = 10;
const TURN_DIVIDER_BORDER = 1;
// Logical width of a screenshot thumbnail beside its question.
export const SHOT_WIDTH = 64;
const SHOT_FLIGHT_MS = 860;

const now = () => GLib.get_monotonic_time() / 1e6;
const clamp = x => Math.max(0, Math.min(x, 1));
const mix = (a, b, t) => a + (b - a) * t;
const IMAGE_MAX_WIDTH = 444;
const IMAGE_MAX_HEIGHT = 300;
const IMAGE_FILE = /\/just-whisper\/images\/[0-9a-f]{16}-(\d+)x(\d+)\.rgba$/;

/** Wraps raw pixels in a Clutter content without decoding anything. */
export function pixelContent(bytes, width, height, stride, hasAlpha = true) {
    const content = St.ImageContent.new_with_preferred_size(width, height);
    const format = hasAlpha ? Cogl.PixelFormat.RGBA_8888 : Cogl.PixelFormat.RGB_888;
    const args = [bytes, format, width, height, stride];
    try {
        content.set_bytes(global.stage.context.get_backend().get_cogl_context(), ...args);
    } catch {
        // GNOME 48 takes no Cogl context.
        content.set_bytes(...args);
    }
    return content;
}

function hostLabel(url) {
    if (!/^https?:\/\//.test(url))
        return GLib.path_get_basename(url.replace(/^file:\/\//, ''));
    return url.replace(/^https?:\/\//, '').split(/[/?#]/)[0].replace(/^www\./, '');
}

function launch(uri) {
    Gio.app_info_launch_default_for_uri(uri, global.create_app_launch_context(0, -1));
}

/**
 * Opens a link or path from an answer. Programs and launchers are only
 * shown in Files, never run, since the text came from a model.
 */
export function openTarget(target) {
    try {
        if (/^https?:\/\//.test(target)) {
            launch(target);
            return;
        }
        let file;
        if (target.startsWith('file://'))
            file = Gio.File.new_for_uri(target);
        else if (target.startsWith('~/'))
            file = Gio.File.new_for_path(GLib.build_filenamev([GLib.get_home_dir(), target.slice(2)]));
        else
            file = Gio.File.new_for_path(target);
        file.query_info_async('standard::type,standard::content-type,access::can-execute',
            Gio.FileQueryInfoFlags.NONE, GLib.PRIORITY_DEFAULT, null, (_file, result) => {
                let info;
                try {
                    info = file.query_info_finish(result);
                } catch {
                    Main.notify('Dosya bulunamadı', target);
                    return;
                }
                const type = info.get_file_type();
                const contentType = info.get_content_type() ?? '';
                const program = type === Gio.FileType.REGULAR &&
                    (info.get_attribute_boolean('access::can-execute') ||
                     contentType === 'application/x-desktop' ||
                     /executable|sharedlib/.test(contentType));
                try {
                    if (program)
                        revealFile(file);
                    else
                        launch(file.get_uri());
                } catch (error) {
                    logError(error, 'Just Whisper: could not open');
                    Main.notify('Açılamadı', target);
                }
            });
    } catch (error) {
        logError(error, 'Just Whisper: could not open');
    }
}

function revealFile(file) {
    Gio.DBus.session.call('org.freedesktop.FileManager1', '/org/freedesktop/FileManager1',
        'org.freedesktop.FileManager1', 'ShowItems', new GLib.Variant('(ass)', [[file.get_uri()], '']),
        null, Gio.DBusCallFlags.NONE, -1, null, (bus, result) => {
            try {
                bus.call_finish(result);
            } catch {
                launch(file.get_parent()?.get_uri() ?? file.get_uri());
            }
        });
}

function setCursor(actor, pointer) {
    // Clutter cursors on actors exist from GNOME 49.
    if (typeof actor.set_cursor_type === 'function')
        actor.set_cursor_type(pointer ? Clutter.CursorType.POINTER : Clutter.CursorType.DEFAULT);
}

function setMarkup(label, markup, fallback) {
    try {
        label.clutter_text.set_markup(markup);
    } catch {
        label.set_text(fallback);
    }
}

const easeOutCubic = t => 1 - (1 - t) ** 3;
const easeInOutCubic = t => (t < 0.5 ? 4 * t ** 3 : 1 - (-2 * t + 2) ** 3 / 2);
function smooth(a, b, x) {
    const t = clamp((x - a) / (b - a));
    return t * t * (3 - 2 * t);
}

// Sub-stepped damped spring (step <= 1/120s) for stability at any refresh rate.
function stepSpring(pos, vel, target, stiffness, damping, dt) {
    const steps = Math.max(1, Math.ceil(dt / (1 / 120)));
    const h = dt / steps;
    for (let i = 0; i < steps; i++) {
        const acc = stiffness * (target - pos) - damping * vel;
        vel += acc * h;
        pos += vel * h;
    }
    return [pos, vel];
}

// Cubic Hermite interpolation from (0, h0) with initial slope m0 to (1, 0) with zero slope.
function hermiteToZero(u, h0, m0) {
    const u2 = u * u;
    const u3 = u2 * u;
    const h00 = 2 * u3 - 3 * u2 + 1;
    const h10 = u3 - 2 * u2 + u;
    return Math.max(0, h00 * h0 + h10 * m0);
}

function drawRoundedRect(cr, half, top, height, radius) {
    const r = Math.min(radius, half, height / 2);
    const k = r * ARC;
    const bottom = top + height;
    cr.moveTo(-half + r, top);
    cr.lineTo(half - r, top);
    cr.curveTo(half - r + k, top, half, top + r - k, half, top + r);
    cr.lineTo(half, bottom - r);
    cr.curveTo(half, bottom - r + k, half - r + k, bottom, half - r, bottom);
    cr.lineTo(-half + r, bottom);
    cr.curveTo(-half + r - k, bottom, -half, bottom - r + k, -half, bottom - r);
    cr.lineTo(-half, top + r);
    cr.curveTo(-half, top + r - k, -half + r - k, top, -half + r, top);
    cr.closePath();
    cr.fill();
}

// Continuous Bezier morph from 24px rounded upper corners (contact=0)
// to smooth concave panel-merging shoulders (contact=1) with zero pop.
function drawAbsorbingCard(cr, half, height, contact) {
    if (height <= 0.5)
        return;
    const botR = Math.min(RADIUS, half * 0.5, height * 0.55);
    const kb = botR * ARC;
    const topR = Math.min(RADIUS, half * 0.5, Math.max(0, height - botR));
    const kt = topR * ARC;
    const flare = 32 * contact;

    // Interpolate upper-left corner endpoints & control handles continuously.
    const topX = mix(half - topR, half + flare, contact);
    const shoulderY = mix(topR, Math.min(height - botR, 18), contact);
    const c1x = mix(half - topR + kt, half + flare * 0.36, contact);
    const c1y = 0;
    const c2x = half;
    const c2y = mix(topR - kt, shoulderY * 0.16, contact);

    cr.moveTo(-topX, 0);
    cr.curveTo(-c1x, c1y, -c2x, c2y, -half, shoulderY);
    cr.lineTo(-half, height - botR);
    cr.curveTo(-half, height - botR + kb, -half + botR - kb, height, -half + botR, height);
    cr.lineTo(half - botR, height);
    cr.curveTo(half - botR + kb, height, half, height - botR + kb, half, height - botR);
    cr.lineTo(half, shoulderY);
    cr.curveTo(c2x, c2y, c1x, c1y, topX, 0);
    cr.closePath();
    cr.fill();
}

function drawRipplePair(cr, t, cardHalf, peakHeight) {
    if (t <= 0 || t >= 1)
        return;
    const travel = 1 - Math.pow(1 - t, 2.2);
    const startX = cardHalf * 0.82;
    const endX = cardHalf + 148;
    const x = mix(startX, endX, travel);
    const height = peakHeight * smooth(0, 0.20, t) * (1 - smooth(0.20, 1, t));
    const width = mix(86, 142, travel);
    for (const sign of [-1, 1]) {
        const cx = sign * x;
        cr.moveTo(cx - width, 0);
        cr.curveTo(cx - width * 0.45, 0, cx - width * 0.4, height, cx, height);
        cr.curveTo(cx + width * 0.4, height, cx + width * 0.45, 0, cx + width, 0);
        cr.closePath();
        cr.fill();
    }
}

function drawBigImpactWaves(cr, elapsed, cardHalf, cardHeight) {
    const peak = 9.5 + 4.5 * Math.sqrt(clamp(cardHeight / 460));
    drawRipplePair(cr, elapsed / BIG_WAVE_SECONDS, cardHalf, peak);
    // Subtle secondary echo ripple for organic liquid settling.
    drawRipplePair(cr, (elapsed - 0.11) / (BIG_WAVE_SECONDS * 0.82), cardHalf, peak * 0.36);
}

export class AssistantCard {
    constructor(onDismiss, onDecision, onRevoke) {
        this._approvalId = null;
        this._onDismiss = onDismiss;
        this._visibleTarget = false;
        this._fadingOut = false;
        this._absorbing = false;
        this._absorbTime = 0;
        this._absorbSnap = null;
        this._compactPill = false;
        this._pillMode = 'hidden'; // 'hidden' | 'wave' | 'spinner'
        this._pillSymbolAlpha = 0;
        this._pillWide = 1;
        this._contentAlpha = 0;

        // Second-order spring state for fluid Dynamic Island morphing.
        this._currentWidth = PILL_WIDTH;
        this._velWidth = 0;
        this._currentHeight = PILL_HEIGHT;
        this._velHeight = 0;
        this._currentTop = PILL_TOP;
        this._velTop = 0;
        this._dictationPush = false;
        this._targetWidth = CARD_WIDTH;
        this._targetHeight = PILL_HEIGHT;

        this._previous = 0;
        this._elapsed = 0;
        this._levels = Array(BARS).fill(0);
        this._targets = Array(BARS).fill(0);
        this._phase = 'hidden';
        this._latestAnswer = '';
        this._copyResetId = 0;
        this._turnViews = [];
        this._seenTurnIds = new Set();
        // Screenshots by turn ID: {rect, content, thumbnail, landed}.
        this._shots = new Map();
        this._flights = new Set();
        // Clutter's frame clock holds timelines weakly. Without a JS reference
        // a garbage collection mid-flight would freeze the screenshot in place.
        this._flightTimers = new Set();
        this._anchorTurnId = null;
        this._anchorPaintId = 0;
        this._topMistTarget = 0;
        this._bottomMistTarget = 0;
        this._edgeBarVisible = false;
        this._edgeBarFadeId = 0;
        this._lastScale = 0;

        // Black, clipped card shell.
        this._shell = new St.Widget({
            layout_manager: new Clutter.BinLayout(),
            style_class: 'jw-card-shell',
            reactive: true,
            track_hover: true,
            can_focus: false,
            visible: false,
            clip_to_allocation: true,
        });
        this._shell.connect('button-press-event', (_actor, event) => {
            if (event.get_button() === Clutter.BUTTON_SECONDARY) {
                this._dismiss();
                return Clutter.EVENT_STOP;
            }
            return Clutter.EVENT_PROPAGATE;
        });
        this._shell.connect('notify::hover', () => {
            this._setHoverControls(this._shell.hover);
        });

        // BinLayout clamps even explicitly sized children to the animated shell.
        // Only the clip should shrink. Keep text and scroll bounds at their final size.
        const contentLayer = new St.Widget({
            layout_manager: new Clutter.FixedLayout(),
            x_expand: true,
            y_expand: true,
        });
        this._shell.add_child(contentLayer);
        this._inner = new St.BoxLayout({
            orientation: Clutter.Orientation.VERTICAL,
            style: `padding: 15px ${CARD_SIDE_PAD}px 0; spacing: 8px; background-color: transparent;`,
        });
        contentLayer.add_child(this._inner);

        // Dedicated scroll + inner mist stack so top/bottom mists align strictly with the
        // scrollable viewport and never obscure the error banner below.
        this._scrollStack = new St.Widget({
            layout_manager: new Clutter.BinLayout(),
            x_expand: true,
            y_expand: false,
            style: 'background-color: transparent;',
        });
        this._inner.add_child(this._scrollStack);

        this._scroll = new St.ScrollView({
            style_class: 'jw-card-scroll',
            x_expand: true,
            y_expand: true,
            reactive: true,
            enable_mouse_scrolling: true,
            overlay_scrollbars: true,
            hscrollbar_policy: St.PolicyType.NEVER,
            vscrollbar_policy: St.PolicyType.EXTERNAL ?? St.PolicyType.AUTOMATIC,
        });
        this._turnsBox = new St.BoxLayout({
            orientation: Clutter.Orientation.VERTICAL,
            x_expand: true,
            style: `spacing: 12px; padding: 0 0 ${BOTTOM_PAD}px 0; background-color: transparent;`,
        });

        if (typeof this._scroll.set_child === 'function')
            this._scroll.set_child(this._turnsBox);
        else
            this._scroll.add_child(this._turnsBox);

        this._scroll.connect('scroll-event', () => {
            this._releaseAnchor();
            this._flashEdgeBar();
            return Clutter.EVENT_PROPAGATE;
        });
        this._bindAdjustment();
        this._scrollStack.add_child(this._scroll);

        // Inner mist overlays: painted once at alpha 1.0, driven cheaply via opacity easing.
        this._topMist = new St.DrawingArea({
            reactive: false,
            can_focus: false,
            x_expand: true,
            y_expand: true,
            x_align: Clutter.ActorAlign.FILL,
            y_align: Clutter.ActorAlign.START,
            opacity: 0,
        });
        this._topMist.connect('repaint', () => this._paintMist(this._topMist, true));
        this._scrollStack.add_child(this._topMist);

        this._bottomMist = new St.DrawingArea({
            reactive: false,
            can_focus: false,
            x_expand: true,
            y_expand: true,
            x_align: Clutter.ActorAlign.FILL,
            y_align: Clutter.ActorAlign.END,
            opacity: 0,
        });
        this._bottomMist.connect('repaint', () => this._paintMist(this._bottomMist, false));
        this._scrollStack.add_child(this._bottomMist);

        // Error banner sits cleanly below _scrollStack (never covered by bottom mist).
        this._errorLabel = new St.Label({
            visible: false,
            x_expand: true,
            style: [
                'color: #f28b82;',
                'background-color: rgba(242, 139, 130, 0.10);',
                'border-radius: 12px;',
                'padding: 8px 12px;',
                'margin-bottom: 14px;',
                'font-size: 12.5px;',
            ].join(' '),
        });
        this._errorLabel.clutter_text.line_wrap = true;
        this._errorLabel.clutter_text.line_wrap_mode = Pango.WrapMode.WORD_CHAR;
        this._errorLabel.clutter_text.ellipsize = Pango.EllipsizeMode.NONE;
        this._inner.add_child(this._errorLabel);

        // Keep consent controls outside the scroll view, including on long plans.
        this._approvalBar = new St.BoxLayout({
            style_class: 'jw-approval-bar',
            x_expand: true,
            visible: false,
        });
        this._approvalBar.add_child(new St.Icon({
            icon_name: 'audio-input-microphone-symbolic',
            icon_size: 14,
            y_align: Clutter.ActorAlign.CENTER,
        }));
        const scope = new St.Label({
            text: 'Bu sohbet için tüm araçlar',
            x_expand: true,
            y_align: Clutter.ActorAlign.CENTER,
        });
        scope.clutter_text.ellipsize = Pango.EllipsizeMode.END;
        this._approvalBar.add_child(scope);
        const decisionButton = (label, approve) => {
            const button = new St.Button({
                label,
                style_class: approve ? 'jw-decision jw-allow' : 'jw-decision',
                reactive: true,
                can_focus: false,
                y_align: Clutter.ActorAlign.CENTER,
            });
            button.connect('clicked', () => {
                const id = this._approvalId;
                if (id === null || !this._visibleTarget || this._phase !== 'ready')
                    return;
                this._approvalId = null;
                onDecision(id, approve);
            });
            this._approvalBar.add_child(button);
            return button;
        };
        this._rejectBtn = decisionButton('Reddet', false);
        this._approveBtn = decisionButton('Onaylıyorum', true);
        this._inner.add_child(this._approvalBar);

        // Centered pill waveform / spinner overlay for follow-up Card -> Pill -> Card morph.
        this._pillOverlay = new St.DrawingArea({
            reactive: false,
            can_focus: false,
            x_align: Clutter.ActorAlign.CENTER,
            y_align: Clutter.ActorAlign.CENTER,
            x_expand: true,
            y_expand: true,
            visible: false,
            opacity: 0,
        });
        this._pillOverlay.connect('repaint', () => this._paintPillOverlay());
        this._shell.add_child(this._pillOverlay);

        // Ultra-thin custom luminous edge scrollbar hugging the right border of the card.
        // Hidden completely when content fits; appears gently on scroll or hover.
        this._edgeBar = new St.DrawingArea({
            reactive: false,
            can_focus: false,
            x_align: Clutter.ActorAlign.END,
            y_align: Clutter.ActorAlign.FILL,
            x_expand: true,
            y_expand: true,
            opacity: 0,
        });
        this._edgeBar.connect('repaint', () => this._paintEdgeBar());
        this._shell.add_child(this._edgeBar);

        // Hover-only controls at top-right corner with native CSS :hover and zero flicker.
        this._hoverActions = new St.BoxLayout({
            orientation: Clutter.Orientation.HORIZONTAL,
            x_align: Clutter.ActorAlign.END,
            y_align: Clutter.ActorAlign.START,
            x_expand: true,
            y_expand: true,
            reactive: false,
            opacity: 0,
            style: 'padding: 8px 12px 0 0; spacing: 6px; background-color: transparent;',
        });
        this._hoverActions.set_pivot_point(1.0, 0.0);

        this._copyBtn = new St.Button({
            label: 'Kopyala',
            style_class: 'jw-hover-btn',
            reactive: true,
            can_focus: false,
            visible: false,
        });
        this._copyBtn.connect('clicked', () => this._copyLatest());

        this._closeBtn = new St.Button({
            style_class: 'jw-hover-btn jw-close-btn',
            reactive: true,
            can_focus: false,
            child: new St.Icon({
                icon_name: 'window-close-symbolic',
                icon_size: 12,
            }),
        });
        this._closeBtn.connect('clicked', () => this._dismiss());
        this._accessTurn = null;
        this._accessBtn = new St.Button({
            child: new St.Icon({icon_name: 'dialog-password-symbolic', icon_size: 14}),
            style_class: 'jw-access-key',
            accessible_name: 'İşlem iznini geri al',
            reactive: true,
            can_focus: false,
            visible: false,
        });
        this._accessBtn.connect('clicked', () => {
            if (this._accessTurn === null || !this._visibleTarget || this._compactPill)
                return;
            const id = this._accessTurn;
            this._accessTurn = null;
            onRevoke(id);
        });
        this._hoverActions.add_child(this._accessBtn);
        this._hoverActions.add_child(this._copyBtn);
        this._hoverActions.add_child(this._closeBtn);
        this._shell.add_child(this._hoverActions);

        // A separate outline keeps the scroll viewport and button positions
        // unchanged when access is granted or revoked.
        this._accessOutline = new St.Widget({
            style_class: 'jw-access-outline',
            reactive: false,
            x_expand: true,
            y_expand: true,
            x_align: Clutter.ActorAlign.FILL,
            y_align: Clutter.ActorAlign.FILL,
            visible: false,
        });
        this._shell.add_child(this._accessOutline);

        // Dedicated non-reactive Cairo surface for full-card liquid return & wide panel ripples.
        this._absorbArea = new St.DrawingArea({
            reactive: false,
            can_focus: false,
            visible: false,
        });
        this._absorbArea.connect('repaint', () => this._paintAbsorb());

        Main.uiGroup.add_child(this._absorbArea);
        Main.uiGroup.add_child(this._shell);
        Main.layoutManager.connectObject('monitors-changed', () => this._syncLayout(), this._shell);
        Main.layoutManager.panelBox.connectObject('notify::height', () => this._syncLayout(), this._shell);

        this._syncMistDimensions();

        this._timeline = new Clutter.Timeline({
            actor: this._shell,
            duration: 1000,
            repeat_count: -1,
        });
        this._timeline.connect('new-frame', () => this._tick());

        this._absorbTimeline = new Clutter.Timeline({
            actor: this._absorbArea,
            duration: 1000,
            repeat_count: -1,
        });
        this._absorbTimeline.connect('new-frame', () => this._tickAbsorb());
    }

    get isVisible() {
        return this._visibleTarget || this._fadingOut;
    }

    setDictationPush(active) {
        const next = Boolean(active);
        if (this._dictationPush === next)
            return;
        this._dictationPush = next;
        if (this.isVisible)
            this._ensureAnimating();
    }

    // Updates audio bar targets only (never restarts geometry or relayouts unnecessarily).
    setWaveLevels(active, levels = []) {
        if (active) {
            this._pillMode = 'wave';
            this._targets = this._targets.map((_, i) => clamp(Number(levels[i]) || 0));
            if (this._compactPill)
                this._ensureAnimating();
        } else {
            this._targets.fill(0);
        }
    }

    update(state, pillMetrics = null) {
        const visible = Boolean(state?.visible);
        if (!visible) {
            this.hide();
            return;
        }

        const wasClosed = !this._visibleTarget && !this._fadingOut;
        if (this._absorbing) {
            this._absorbing = false;
            this._absorbSnap = null;
            this._absorbTimeline.stop();
            this._absorbArea.hide();
        }
        this._visibleTarget = true;
        this._fadingOut = false;
        this._phase = state.phase || 'ready';
        this._approvalId = this._phase === 'ready' && !state.error && !state.tools_approved
            ? state.approval_id ?? null : null;
        this._approvalBar.visible = this._approvalId !== null;

        const turns = Array.isArray(state.turns) ? state.turns : [];
        const lastTurn = turns.length > 0 ? turns[turns.length - 1] : null;
        this._latestAnswer = lastTurn?.answer?.trim() || '';
        this._copyBtn.visible = this._latestAnswer.length > 0;

        // Genuine Dynamic Island follow-up morph:
        // While listening or transcribing a follow-up (or initial transcribing before any turn),
        // morph cleanly into the 172x48 AI voice pill with blue bars -> blue spinner ring.
        const shouldBeCompactPill = this._phase === 'listening'
            || (this._phase === 'transcribing' && !state.error);
        const wasCompact = this._compactPill;
        this._compactPill = shouldBeCompactPill;

        if (shouldBeCompactPill) {
            this._pillMode = this._phase === 'listening' ? 'wave' : 'spinner';
            this._pillOverlay.show();
            this._setHoverControls(false);
            if (!wasCompact)
                this._releaseAnchor();
        } else if (wasCompact) {
            this._pillMode = 'hidden';
        }

        this._accessTurn = state.tools_approved && !shouldBeCompactPill ? lastTurn?.id ?? null : null;
        this._accessBtn.visible = this._accessTurn !== null;
        this._accessOutline.visible = Boolean(state.tools_approved);
        this._stateError = Boolean(state.error);
        const newlyAddedTurnId = this._syncTurns(turns, state.activity || '');

        if (state.error) {
            this._errorLabel.set_text(state.error);
            if (!this._errorLabel.visible) {
                this._errorLabel.visible = true;
                this._errorLabel.opacity = 0;
                this._errorLabel.ease({
                    opacity: 255,
                    duration: 200,
                    mode: Clutter.AnimationMode.EASE_OUT_CUBIC,
                });
            }
        } else {
            this._errorLabel.visible = false;
        }

        if (wasClosed) {
            const scale = St.ThemeContext.get_for_stage(global.stage).scale_factor;
            if (pillMetrics) {
                this._currentWidth = pillMetrics.width * scale;
                this._currentHeight = pillMetrics.height * scale;
                this._currentTop = pillMetrics.top * scale;
                this._velHeight = 0;
            } else {
                // Smooth drop out of the panel if no pill was visible beforehand.
                this._currentWidth = 124 * scale;
                this._currentHeight = 8 * scale;
                this._currentTop = 0;
                this._velHeight = 860 * scale;
            }
            this._velWidth = 0;
            this._velTop = 0;
            this._contentAlpha = 0;
            this._pillSymbolAlpha = shouldBeCompactPill ? 1 : 0;
            this._pillWide = this._phase === 'listening' ? 1 : 0;
            this._anchorTurnId = null;
            this._hoverActions.opacity = 0;
            this._shell.opacity = 255;
            this._inner.opacity = 0;
            this._resetScrollTop();
            this._shell.show();
        }
        if ((wasClosed || wasCompact) && !shouldBeCompactPill)
            this._setHoverControls(this._shell.hover);

        // A reloaded card may receive the entire conversation on its first update.
        if (newlyAddedTurnId !== null && this._turnViews.length > 1) {
            this._anchorTurnId = newlyAddedTurnId;
        }

        this._syncMistDimensions();
        if (!shouldBeCompactPill)
            this._measureTarget();
        this._applyGeometry();
        if (this._anchorTurnId !== null && !shouldBeCompactPill)
            this._scheduleAnchor();
        else
            this._updateMistOpacity();
        this._ensureAnimating();
    }

    hide() {
        if (!this._visibleTarget && !this._fadingOut)
            return;
        this._visibleTarget = false;
        this._fadingOut = true;
        this._compactPill = false;
        this._pillMode = 'hidden';
        this._phase = 'hidden';
        this._releaseAnchor();
        this._setHoverControls(false, 90);
        this._ensureAnimating();
    }

    hideImmediate() {
        this._visibleTarget = false;
        this._fadingOut = false;
        this._absorbing = false;
        this._compactPill = false;
        this._pillMode = 'hidden';
        this._absorbSnap = null;
        this._phase = 'hidden';
        this._releaseAnchor();
        this._timeline.stop();
        this._absorbTimeline.stop();
        this._shell.hide();
        this._absorbArea.hide();
        this._pillOverlay.hide();
        this._resetContent();
    }

    _dismiss() {
        this.hide();
        if (this._onDismiss)
            this._onDismiss();
    }

    _setHoverControls(hovered, duration = 140) {
        const show = hovered && this._visibleTarget && !this._compactPill;
        this._hoverActions.remove_all_transitions();
        this._hoverActions.ease({
            opacity: show ? 245 : 0,
            scale_x: show ? 1.0 : 0.94,
            scale_y: show ? 1.0 : 0.94,
            duration,
            mode: Clutter.AnimationMode.EASE_OUT_QUAD,
        });
        this._updateEdgeBarVisibility();
    }

    _resetContent() {
        this._clearShots();
        for (const view of this._turnViews)
            view.container.destroy();
        this._turnViews = [];
        this._seenTurnIds.clear();
        this._releaseAnchor();
        this._errorLabel.visible = false;
        this._approvalBar.visible = false;
        this._approvalId = null;
        this._accessTurn = null;
        this._accessBtn.hide();
        this._accessOutline.hide();
        this._latestAnswer = '';
        this._topMist.opacity = 0;
        this._bottomMist.opacity = 0;
        this._topMistTarget = 0;
        this._bottomMistTarget = 0;
        this._hideEdgeBarImmediate();
    }

    _releaseAnchor() {
        this._anchorTurnId = null;
        if (this._anchorPaintId) {
            global.stage.disconnect(this._anchorPaintId);
            this._anchorPaintId = 0;
        }
    }

    _beginAbsorb() {
        const monitor = Main.layoutManager.primaryMonitor;
        if (!monitor) {
            this.hideImmediate();
            return;
        }
        const scale = St.ThemeContext.get_for_stage(global.stage).scale_factor;
        const panel = Main.layoutManager.panelBox;
        const panelBottom = panel.visible ? panel.y + panel.height : monitor.y;

        // Snapshot the shell's actual rendered bounds so clamped cards never jump horizontally.
        const [allocX, allocY] = this._shell.get_transformed_position();
        const [allocW, allocH] = this._shell.get_size();
        const w = Math.max(48, allocW / scale);
        const h = Math.max(PILL_HEIGHT, allocH / scale);
        const top = Math.max(0, (allocY - panelBottom) / scale);
        const cardCenterX = allocX + allocW / 2;
        const absorbDuration = 0.30 + 0.12 * clamp(h / 460);
        const canvasW = Math.ceil(w + 2 * WAVE_MARGIN);
        const canvasH = Math.ceil(top + h + 28);

        this._absorbSnap = {w, h, top, absorbDuration, canvasW, canvasH};
        this._absorbTime = 0;
        this._absorbPrevious = now();
        this._absorbing = true;
        this._fadingOut = false;

        this._timeline.stop();
        this._absorbArea.set_size(Math.round(canvasW * scale), Math.round(canvasH * scale));
        this._absorbArea.set_position(
            Math.round(cardCenterX - (canvasW / 2) * scale),
            Math.ceil(panelBottom),
        );
        this._absorbArea.show();
        this._absorbArea.queue_repaint();
        this._shell.hide();
        this._pillOverlay.hide();
        this._resetContent();
        this._absorbTimeline.start();
    }

    _tickAbsorb() {
        const t = now();
        const dt = Math.min(0.033, Math.max(0.001, t - this._absorbPrevious));
        this._absorbPrevious = t;
        this._absorbTime += dt;
        const total = LIFT_SECONDS + Math.max(this._absorbSnap?.absorbDuration ?? 0.36, BIG_WAVE_SECONDS + 0.12);
        if (this._absorbTime >= total) {
            this._absorbing = false;
            this._absorbSnap = null;
            this._absorbTimeline.stop();
            this._absorbArea.hide();
            return;
        }
        this._absorbArea.queue_repaint();
    }

    _paintAbsorb() {
        const snap = this._absorbSnap;
        if (!snap)
            return;
        const cr = this._absorbArea.get_context();
        try {
            const [surfaceW, surfaceH] = this._absorbArea.get_surface_size();
            if (surfaceW <= 0 || surfaceH <= 0)
                return;
            cr.scale(surfaceW / snap.canvasW, surfaceH / snap.canvasH);
            cr.translate(snap.canvasW / 2, 0);
            cr.setSourceRGB(0, 0, 0);

            const s = this._absorbTime;
            if (s < LIFT_SECONDS) {
                const u = clamp(s / LIFT_SECONDS);
                const yTop = snap.top * (1 - Math.pow(u, 1.65));
                const half = (snap.w / 2) * (1 - 0.03 * u * u);
                drawRoundedRect(cr, half, yTop, snap.h, RADIUS);
            } else {
                const elapsed = s - LIFT_SECONDS;
                drawBigImpactWaves(cr, elapsed, snap.w / 2, snap.h);
                if (elapsed < snap.absorbDuration) {
                    const at = clamp(elapsed / snap.absorbDuration);
                    const contact = smooth(0, 0.45, at);
                    // Match incoming upward lift velocity (px/s) into a smooth Hermite curve.
                    const liftEndVel = 1.65 * snap.top / LIFT_SECONDS;
                    const slope0 = -liftEndVel * snap.absorbDuration;
                    const curH = hermiteToZero(at, snap.h, slope0);
                    const curHalf = (snap.w / 2) * (0.97 + 0.08 * smooth(0, 0.72, at));
                    drawAbsorbingCard(cr, curHalf, curH, contact);
                }
            }
        } finally {
            cr.$dispose();
        }
    }

    // Identical cool-blue 25px waveform bars and processing ring as animation.js.
    _paintPillOverlay() {
        const cr = this._pillOverlay.get_context();
        try {
            const [w, h] = this._pillOverlay.get_surface_size();
            if (w <= 0 || h <= 0)
                return;
            const scale = St.ThemeContext.get_for_stage(global.stage).scale_factor;
            const alpha = this._pillSymbolAlpha;
            if (alpha <= 0.01)
                return;

            cr.translate(w / 2, h / 2);
            cr.setLineWidth(2.5 * scale);
            cr.setLineCap(Cairo.LineCap.ROUND);

            const wave = smooth(0.28, 0.92, this._pillWide);
            if (wave > 0.01) {
                for (let i = 0; i < BARS; i++) {
                    const height = (3 + this._levels[i] * 25) * scale * wave;
                    const x = (i - 10) * 6 * scale;
                    cr.setSourceRGBA(0.60, 0.78, 1.0, wave * alpha);
                    cr.moveTo(x, -height / 2);
                    cr.lineTo(x, height / 2);
                    cr.stroke();
                }
            }
            const spin = 1 - smooth(0.12, 0.52, this._pillWide);
            if (spin > 0.01) {
                const angle = this._elapsed * 4;
                cr.setSourceRGBA(0.60, 0.78, 1.0, spin * alpha);
                cr.arc(0, 0, 9 * scale, angle, angle + 4.3 * spin);
                cr.stroke();
            }
        } finally {
            cr.$dispose();
        }
    }

    _syncTurns(turns, liveActivity) {
        let newlyAddedTurnId = null;
        const incomingIds = new Set(turns.map((t, idx) => t.id ?? (idx + 1)));

        // Remove evicted or cleared turns by ID.
        for (let i = this._turnViews.length - 1; i >= 0; i--) {
            if (!incomingIds.has(this._turnViews[i].id)) {
                this._shots.delete(this._turnViews[i].id);
                this._turnViews[i].container.destroy();
                this._turnViews.splice(i, 1);
            }
        }

        for (let i = 0; i < turns.length; i++) {
            const turn = turns[i];
            const id = turn.id ?? (i + 1);
            const isLatest = i === turns.length - 1;
            let view = this._turnViews.find(v => v.id === id);

            if (!view) {
                const container = new St.BoxLayout({
                    orientation: Clutter.Orientation.VERTICAL,
                    x_expand: true,
                    style: i > 0
                        ? `spacing: 6px; padding-top: ${TURN_DIVIDER_PAD}px; border-top: ${TURN_DIVIDER_BORDER}px solid rgba(255, 255, 255, 0.08);`
                        : 'spacing: 6px;',
                });

                // Reserve right padding so hover Copy/Close buttons never overlap the question.
                const questionLabel = new St.Label({
                    text: turn.question || '',
                    x_expand: true,
                    style: 'color: rgba(255, 255, 255, 0.56); font-size: 12.5px; font-weight: 600; padding-right: 123px;',
                });
                questionLabel.clutter_text.line_wrap = true;
                questionLabel.clutter_text.line_wrap_mode = Pango.WrapMode.WORD_CHAR;
                questionLabel.clutter_text.ellipsize = Pango.EllipsizeMode.NONE;

                // Landing spot for a screenshot of the user's screen.
                const shotFrame = new St.Widget({
                    style_class: 'jw-shot',
                    layout_manager: new Clutter.FixedLayout(),
                    clip_to_allocation: true,
                    visible: false,
                    y_align: Clutter.ActorAlign.START,
                });
                const questionRow = new St.BoxLayout({
                    x_expand: true,
                    style: 'spacing: 10px;',
                });
                questionRow.add_child(shotFrame);
                questionRow.add_child(questionLabel);
                container.add_child(questionRow);

                // In-turn activity placeholder directly under the question (never moves _scroll!).
                const activityLabel = new St.Label({
                    text: '',
                    visible: false,
                    x_expand: true,
                    style: 'color: rgba(154, 198, 255, 0.85); font-size: 12.5px; font-weight: 500;',
                });
                activityLabel.clutter_text.line_wrap = true;
                activityLabel.clutter_text.line_wrap_mode = Pango.WrapMode.WORD_CHAR;
                activityLabel.clutter_text.ellipsize = Pango.EllipsizeMode.NONE;
                container.add_child(activityLabel);

                const answerBox = new St.BoxLayout({
                    orientation: Clutter.Orientation.VERTICAL,
                    x_expand: true,
                    style: 'spacing: 7px;',
                });
                container.add_child(answerBox);

                const sourcesBox = new St.BoxLayout({
                    orientation: Clutter.Orientation.HORIZONTAL,
                    x_expand: true,
                    visible: false,
                    style: 'spacing: 6px; padding-top: 4px;',
                });
                container.add_child(sourcesBox);

                // Fade question cleanly with ZERO translation_y so allocated Y stays rock-steady.
                container.opacity = 0;
                this._turnsBox.add_child(container);
                container.ease({
                    opacity: 255,
                    duration: 220,
                    mode: Clutter.AnimationMode.EASE_OUT_QUAD,
                });

                view = {
                    id,
                    container,
                    questionLabel,
                    shotFrame,
                    shot: null,
                    activityLabel,
                    answerBox,
                    sourcesBox,
                    blocks: [],
                    renderedSourcesKey: '',
                    lastActivity: '',
                };
                this._turnViews.push(view);
                if (!this._seenTurnIds.has(id)) {
                    this._seenTurnIds.add(id);
                    newlyAddedTurnId = id;
                }
            }

            // Update divider style if eviction shifted a turn into index 0.
            const expectedStyle = i > 0
                ? `spacing: 6px; padding-top: ${TURN_DIVIDER_PAD}px; border-top: ${TURN_DIVIDER_BORDER}px solid rgba(255, 255, 255, 0.08);`
                : 'spacing: 6px;';
            if (view.container.style !== expectedStyle)
                view.container.set_style(expectedStyle);

            const targetOpacity = isLatest ? 255 : 155;
            if (view.container.opacity > 0 && view.container.opacity !== targetOpacity) {
                view.container.ease({
                    opacity: targetOpacity,
                    duration: 200,
                    mode: Clutter.AnimationMode.EASE_OUT_QUAD,
                });
            }

            const question = turn.question || '';
            if (view.questionLabel.text !== question)
                view.questionLabel.set_text(question);

            // Hold the spot open while the screenshot is on its way.
            const shot = this._shots.get(id);
            const awaitingShot = Boolean(turn.screen) && isLatest && !this._stateError
                && (this._phase === 'thinking' || this._phase === 'streaming');
            view.shotFrame.visible = Boolean(shot) || awaitingShot;
            if (shot)
                this._attachShot(view, shot);

            const hasAnswer = Boolean((turn.answer || '').trim());
            const showActivity = isLatest
                && (this._phase === 'thinking' || (!hasAnswer && this._phase === 'streaming'))
                && Boolean(liveActivity);
            if (showActivity) {
                if (!view.activityLabel.visible || view.lastActivity !== liveActivity) {
                    view.lastActivity = liveActivity;
                    view.activityLabel.set_text(liveActivity);
                    view.activityLabel.visible = true;
                }
            } else {
                view.activityLabel.visible = false;
                view.lastActivity = '';
            }

            this._syncAnswerBlocks(view, turn.answer || '', Array.isArray(turn.images) ? turn.images : []);
            this._syncSources(view, Array.isArray(turn.sources) ? turn.sources : []);
        }

        return newlyAddedTurnId;
    }

    /** Actors that must not appear in a screenshot of the user's screen. */
    captureActors() {
        return [this._shell, this._absorbArea, ...this._flights];
    }

    /**
     * Flies a fresh screenshot from its monitor into the turn's thumbnail.
     * `content` is the whole stage; `rect` is the captured monitor in stage
     * coordinates.
     */
    flyScreenshot(turnId, content, rect) {
        const shot = {rect, content, thumbnail: null, landed: false};
        this._shots.set(turnId, shot);
        const view = this._turnViews.find(v => v.id === turnId);
        if (view) {
            view.shotFrame.visible = true;
            this._attachShot(view, shot);
        }

        const flyer = new Clutter.Actor({
            content,
            reactive: false,
            width: global.stage.width,
            height: global.stage.height,
        });
        flyer.set_clip(rect.x, rect.y, rect.width, rect.height);
        const flash = new St.Widget({
            style_class: 'jw-shot-flash',
            reactive: false,
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            opacity: 110,
        });
        Main.uiGroup.add_child(flyer);
        Main.uiGroup.add_child(flash);
        this._flights.add(flyer);
        this._flights.add(flash);
        flash.ease({
            opacity: 0,
            duration: 320,
            mode: Clutter.AnimationMode.EASE_OUT_QUAD,
            onStopped: () => {
                this._flights.delete(flash);
                flash.destroy();
            },
        });

        const timeline = new Clutter.Timeline({actor: flyer, duration: SHOT_FLIGHT_MS});
        const flight = {timeline, watchdog: 0};
        this._flightTimers.add(flight);
        const place = progress => {
            const target = this._shotTarget(turnId, rect);
            const fit = target.width / rect.width;
            // Shrink early, travel smoothly: the shot lifts off, then glides in.
            const size = mix(1, fit, easeOutCubic(progress));
            const travel = easeInOutCubic(progress);
            const x = mix(rect.x, target.x, travel);
            const y = mix(rect.y, target.y + (target.height - rect.height * fit) / 2, travel);
            flyer.set_scale(size, size);
            flyer.set_position(x - rect.x * size, y - rect.y * size);
        };
        place(0);
        timeline.connect('new-frame', () => place(timeline.get_progress()));
        const land = () => {
            if (!this._flightTimers.delete(flight))
                return;
            if (flight.watchdog)
                GLib.source_remove(flight.watchdog);
            timeline.stop();
            this._flights.delete(flyer);
            flyer.destroy();
            shot.landed = true;
            if (shot.thumbnail)
                shot.content = null;
            this._reattachShot(turnId, true);
        };
        timeline.connect('completed', land);
        // Never leave a frozen screenshot on screen, even if frames stall.
        flight.watchdog = GLib.timeout_add(GLib.PRIORITY_DEFAULT, SHOT_FLIGHT_MS + 600, () => {
            flight.watchdog = 0;
            land();
            return GLib.SOURCE_REMOVE;
        });
        timeline.start();
    }

    /** Swaps the stage-sized texture for a small one once it is encoded. */
    setShotThumbnail(turnId, thumbnail) {
        const shot = this._shots.get(turnId);
        if (!shot)
            return;
        shot.thumbnail = thumbnail;
        if (!shot.landed)
            return;
        shot.content = null;
        this._reattachShot(turnId, false);
    }

    _reattachShot(turnId, pulse) {
        const view = this._turnViews.find(v => v.id === turnId);
        const shot = this._shots.get(turnId);
        if (!view || !shot)
            return;
        view.shot = null;
        view.shotFrame.visible = true;
        this._attachShot(view, shot);
        if (pulse)
            this._pulseShot(view);
    }

    _attachShot(view, shot) {
        if (!shot || view.shot === shot)
            return;
        view.shot = shot;
        const frame = view.shotFrame;
        const height = Math.max(1, Math.round(SHOT_WIDTH * shot.rect.height / shot.rect.width));
        frame.set_style(`width: ${SHOT_WIDTH}px; height: ${height}px;`);
        frame.destroy_all_children();

        const scale = St.ThemeContext.get_for_stage(global.stage).scale_factor;
        const width = SHOT_WIDTH * scale;
        const image = new Clutter.Actor({reactive: false, opacity: shot.landed ? 255 : 0});
        if (shot.thumbnail) {
            image.set_content(shot.thumbnail);
            image.set_size(width, height * scale);
        } else if (shot.content) {
            // Show the captured monitor out of the full stage texture.
            const fit = width / shot.rect.width;
            image.set_content(shot.content);
            image.set_size(global.stage.width, global.stage.height);
            image.set_scale(fit, fit);
            image.set_position(-shot.rect.x * fit, -shot.rect.y * fit);
        }
        frame.add_child(image);
        frame.add_child(new St.Widget({
            style_class: 'jw-shot-ring',
            width,
            height: height * scale,
        }));
    }

    _pulseShot(view) {
        const frame = view.shotFrame;
        frame.set_pivot_point(0.5, 0.5);
        frame.remove_all_transitions();
        frame.set_scale(1.14, 1.14);
        frame.ease({
            scale_x: 1,
            scale_y: 1,
            duration: 260,
            mode: Clutter.AnimationMode.EASE_OUT_BACK,
        });
    }

    _shotTarget(turnId, rect) {
        const scale = St.ThemeContext.get_for_stage(global.stage).scale_factor;
        const view = this._turnViews.find(v => v.id === turnId);
        const frame = view?.shotFrame;
        if (frame?.visible && frame.mapped && this._contentAlpha > 0.5) {
            const [x, y] = frame.get_transformed_position();
            const [width, height] = frame.get_transformed_size();
            if (width > 0 && height > 0)
                return {x, y, width, height};
        }
        // The card is still opening. Aim at the top of the island.
        const width = SHOT_WIDTH * scale;
        const height = width * rect.height / rect.width;
        if (this._shell.visible) {
            const [x, y] = this._shell.get_transformed_position();
            const [shellWidth, shellHeight] = this._shell.get_transformed_size();
            return {
                x: x + shellWidth / 2 - width / 2,
                y: y + Math.min(shellHeight, PILL_HEIGHT * scale) / 2 - height / 2,
                width,
                height,
            };
        }
        const monitor = Main.layoutManager.primaryMonitor ?? rect;
        return {x: monitor.x + monitor.width / 2 - width / 2, y: monitor.y, width, height};
    }

    _clearShots() {
        for (const flight of this._flightTimers) {
            if (flight.watchdog)
                GLib.source_remove(flight.watchdog);
            flight.timeline.stop();
        }
        this._flightTimers.clear();
        for (const actor of this._flights)
            actor.destroy();
        this._flights.clear();
        this._shots.clear();
    }

    _syncAnswerBlocks(view, answer, images = []) {
        const blocks = parseAnswer(answer);

        // Rebuild from the first block whose kind changed, e.g. when a
        // streamed "```" turns a paragraph into a code block.
        let keep = Math.min(blocks.length, view.blocks.length);
        for (let b = 0; b < keep; b++) {
            if (view.blocks[b].kind !== blocks[b].kind) {
                keep = b;
                break;
            }
        }
        for (const entry of view.blocks.splice(keep))
            entry.actor.destroy();

        let newIndex = 0;
        for (let b = 0; b < blocks.length; b++) {
            const block = blocks[b];
            let entry = view.blocks[b];
            if (!entry) {
                if (block.kind === 'code')
                    entry = this._createCodeBlock();
                else if (block.kind === 'image')
                    entry = this._createImageBlock();
                else
                    entry = this._createTextBlock();
                const actor = entry.actor;
                actor.opacity = 0;
                actor.translation_y = -7;
                view.answerBox.add_child(actor);
                actor.ease({
                    opacity: 255,
                    translation_y: 0,
                    delay: Math.min(newIndex, 4) * 35,
                    duration: 240,
                    mode: Clutter.AnimationMode.EASE_OUT_CUBIC,
                });
                newIndex++;
                view.blocks.push(entry);
            }

            if (block.kind === 'image') {
                this._updateImageBlock(entry, block, images.find(image => image.url === block.url));
                continue;
            }
            if (entry.raw === block.raw && entry.lang === block.lang)
                continue;
            entry.raw = block.raw;
            entry.lang = block.lang;
            if (block.kind === 'code') {
                entry.code = block.raw;
                entry.langLabel.set_text(languageName(block.lang));
                setMarkup(entry.label, highlightCode(block.raw, block.lang), block.raw);
            } else {
                const {markup, links} = renderMarkdown(block.raw);
                entry.links = links;
                setMarkup(entry.label, markup, block.raw);
            }
        }
    }

    _createTextBlock() {
        const label = new St.Label({
            x_expand: true,
            style: 'color: #ffffff; font-size: 13.5px;',
        });
        label.clutter_text.line_wrap = true;
        label.clutter_text.line_wrap_mode = Pango.WrapMode.WORD_CHAR;
        label.clutter_text.ellipsize = Pango.EllipsizeMode.NONE;
        const entry = {kind: 'text', actor: label, label, raw: '', links: []};

        // Links and paths are spans of one label. Find the one under the pointer.
        label.reactive = true;
        label.connect('button-release-event', (_actor, event) => {
            if (event.get_button() !== Clutter.BUTTON_PRIMARY)
                return Clutter.EVENT_PROPAGATE;
            const target = this._linkAt(entry, event);
            if (!target)
                return Clutter.EVENT_PROPAGATE;
            openTarget(target);
            return Clutter.EVENT_STOP;
        });
        label.connect('motion-event', (_actor, event) => {
            setCursor(label, Boolean(this._linkAt(entry, event)));
            return Clutter.EVENT_PROPAGATE;
        });
        label.connect('leave-event', () => {
            setCursor(label, false);
            return Clutter.EVENT_PROPAGATE;
        });
        return entry;
    }

    _linkAt(entry, event) {
        if (!entry.links.length)
            return null;
        const text = entry.label.clutter_text;
        const [x, y] = event.get_coords();
        const [ok, localX, localY] = text.transform_stage_point(x, y);
        if (!ok)
            return null;
        const layout = text.get_layout();
        const [inside, index] = layout.xy_to_index(localX * Pango.SCALE, localY * Pango.SCALE);
        if (!inside)
            return null;
        // Pango gives a UTF-8 byte offset. Links are found by their text.
        const plain = text.get_text();
        const bytes = new TextEncoder().encode(plain);
        const position = new TextDecoder().decode(bytes.slice(0, index)).length;
        for (const link of entry.links) {
            for (let from = plain.indexOf(link.text); from >= 0;
                from = plain.indexOf(link.text, from + link.text.length)) {
                if (position >= from && position < from + link.text.length)
                    return link.target;
            }
        }
        return null;
    }

    _createImageBlock() {
        const frame = new St.Widget({
            style_class: 'jw-image-frame',
            layout_manager: new Clutter.BinLayout(),
            clip_to_allocation: true,
        });
        const picture = new Clutter.Actor({
            x_expand: true,
            y_expand: true,
            content_gravity: Clutter.ContentGravity.RESIZE_ASPECT,
        });
        const status = new St.Label({
            style_class: 'jw-image-status',
            x_align: Clutter.ActorAlign.CENTER,
            y_align: Clutter.ActorAlign.CENTER,
        });
        frame.add_child(picture);
        frame.add_child(status);
        const caption = new St.Label({style_class: 'jw-image-caption', x_expand: true});
        caption.clutter_text.line_wrap = true;
        caption.clutter_text.line_wrap_mode = Pango.WrapMode.WORD_CHAR;
        const box = new St.BoxLayout({
            orientation: Clutter.Orientation.VERTICAL,
            style: 'spacing: 6px;',
        });
        box.add_child(frame);
        box.add_child(caption);
        const button = new St.Button({
            style_class: 'jw-image',
            reactive: true,
            can_focus: false,
            x_expand: false,
            x_align: Clutter.ActorAlign.START,
            child: box,
        });
        const entry = {
            kind: 'image', actor: button, frame, picture, status, caption,
            url: '', key: '', loadedPath: null, destroyed: false,
        };
        button.connect('clicked', () => entry.url && openTarget(entry.url));
        button.connect('notify::hover', () => setCursor(button, button.hover && Boolean(entry.url)));
        button.connect('destroy', () => {
            entry.destroyed = true;
        });
        return entry;
    }

    _updateImageBlock(entry, block, image) {
        const state = image?.state ?? 'loading';
        const key = `${block.raw}|${state}|${image?.path ?? ''}`;
        if (entry.key === key)
            return;
        entry.key = key;
        entry.raw = block.raw;
        entry.url = block.url;
        const host = hostLabel(block.url);
        entry.caption.set_text(block.alt ? `${block.alt}  ·  ${host}` : host);

        if (state === 'ready' && image.path) {
            let width = Math.min(IMAGE_MAX_WIDTH,
                image.width / St.ThemeContext.get_for_stage(global.stage).scale_factor);
            let height = width * image.height / image.width;
            if (height > IMAGE_MAX_HEIGHT) {
                height = IMAGE_MAX_HEIGHT;
                width = height * image.width / image.height;
            }
            entry.frame.set_style(`width: ${Math.round(width)}px; height: ${Math.round(height)}px;`);
            entry.status.visible = false;
            this._loadImage(entry, image);
            return;
        }
        entry.frame.set_style(`width: 260px; height: ${state === 'failed' ? 64 : 150}px;`);
        entry.picture.set_content(null);
        entry.loadedPath = null;
        entry.status.visible = true;
        entry.status.set_text(state === 'failed' ? 'Görsel açılamadı' : 'Görsel yükleniyor…');
    }

    _loadImage(entry, image) {
        if (entry.loadedPath === image.path)
            return;
        const match = image.path.match(IMAGE_FILE);
        if (!match || image.path.includes('/../') || Number(match[1]) !== image.width ||
            Number(match[2]) !== image.height)
            return;
        entry.loadedPath = image.path;
        const file = Gio.File.new_for_path(image.path);
        file.load_contents_async(null, (_file, result) => {
            if (entry.destroyed || entry.loadedPath !== image.path)
                return;
            try {
                const [, bytes] = file.load_contents_finish(result);
                if (bytes.length !== image.width * image.height * 4)
                    throw new Error('Unexpected image size');
                entry.picture.set_content(pixelContent(new GLib.Bytes(bytes),
                    image.width, image.height, image.width * 4));
                entry.picture.opacity = 0;
                entry.picture.ease({
                    opacity: 255,
                    duration: 220,
                    mode: Clutter.AnimationMode.EASE_OUT_QUAD,
                });
            } catch (error) {
                logError(error, 'Just Whisper: image');
                entry.status.visible = true;
                entry.status.set_text('Görsel açılamadı');
            }
        });
    }

    _createCodeBlock() {
        const box = new St.BoxLayout({
            orientation: Clutter.Orientation.VERTICAL,
            style_class: 'jw-code',
            x_expand: true,
        });
        const header = new St.BoxLayout({style_class: 'jw-code-header', x_expand: true});
        const langLabel = new St.Label({
            style_class: 'jw-code-lang',
            x_expand: true,
            y_align: Clutter.ActorAlign.CENTER,
        });
        const copy = new St.Button({
            label: 'Kopyala',
            style_class: 'jw-code-copy',
            reactive: true,
            can_focus: false,
        });
        header.add_child(langLabel);
        header.add_child(copy);
        box.add_child(header);

        // Wrap long lines. A horizontal scroller would steal vertical scrolls
        // from the card.
        const label = new St.Label({style_class: 'jw-code-text', x_expand: true});
        label.clutter_text.line_wrap = true;
        label.clutter_text.line_wrap_mode = Pango.WrapMode.WORD_CHAR;
        label.clutter_text.ellipsize = Pango.EllipsizeMode.NONE;
        box.add_child(label);

        const entry = {kind: 'code', actor: box, label, langLabel, raw: '', code: '', resetId: 0};
        copy.connect('clicked', () => {
            St.Clipboard.get_default().set_text(St.ClipboardType.CLIPBOARD, entry.code);
            copy.set_label('Kopyalandı');
            if (entry.resetId)
                GLib.source_remove(entry.resetId);
            entry.resetId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1400, () => {
                entry.resetId = 0;
                copy.set_label('Kopyala');
                return GLib.SOURCE_REMOVE;
            });
        });
        box.connect('destroy', () => {
            if (entry.resetId)
                GLib.source_remove(entry.resetId);
            entry.resetId = 0;
        });
        return entry;
    }

    _syncSources(view, sources) {
        const key = sources.map(s => `${s.label}|${s.url}`).join(';');
        if (key === view.renderedSourcesKey)
            return;
        view.renderedSourcesKey = key;
        view.sourcesBox.destroy_all_children();
        if (!sources.length) {
            view.sourcesBox.visible = false;
            return;
        }
        view.sourcesBox.visible = true;
        sources.slice(0, 4).forEach((src, index) => {
            const chip = new St.Button({
                label: src.label || 'Kaynak',
                style_class: 'jw-source-chip',
                reactive: true,
                can_focus: false,
            });
            chip.connect('clicked', () => {
                try {
                    Gio.AppInfo.launch_default_for_uri(src.url, null);
                } catch {
                    // Ignore invalid URLs.
                }
            });
            chip.opacity = 0;
            chip.translation_y = -5;
            view.sourcesBox.add_child(chip);
            chip.ease({
                opacity: 255,
                translation_y: 0,
                delay: index * 35,
                duration: 220,
                mode: Clutter.AnimationMode.EASE_OUT_CUBIC,
            });
        });
    }

    _copyLatest() {
        if (!this._latestAnswer)
            return;
        St.Clipboard.get_default().set_text(St.ClipboardType.CLIPBOARD, this._latestAnswer);
        this._copyBtn.set_label('Kopyalandı');
        if (this._copyResetId) {
            GLib.source_remove(this._copyResetId);
            this._copyResetId = 0;
        }
        this._copyResetId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1400, () => {
            this._copyResetId = 0;
            if (this._copyBtn)
                this._copyBtn.set_label('Kopyala');
            return GLib.SOURCE_REMOVE;
        });
    }

    _vadjustment() {
        return this._scroll.vadjustment ?? this._scroll.get_vscroll_bar?.()?.adjustment ?? null;
    }

    _bindAdjustment() {
        const adj = this._vadjustment();
        if (!adj || this._adjBound)
            return;
        this._adjBound = true;
        // Single post-allocation hook: never mutate actor sizes inside these callbacks!
        adj.connectObject(
            'changed', () => {
                this._updateMistOpacity();
                this._updateEdgeBarVisibility();
                this._edgeBar.queue_repaint();
                if (this._visibleTarget && !this._compactPill && this._anchorTurnId !== null)
                    this._scheduleAnchor();
            },
            'notify::value', () => {
                this._updateMistOpacity();
                this._edgeBar.queue_repaint();
            },
            this._shell,
        );
    }

    _activeTurnTop() {
        if (this._turnViews.length <= 1)
            return 0;
        const latest = this._turnViews[this._turnViews.length - 1];
        const scale = St.ThemeContext.get_for_stage(global.stage).scale_factor;
        return Math.max(0, latest.container.y + (TURN_DIVIDER_PAD + TURN_DIVIDER_BORDER) * scale);
    }

    _isScrollable() {
        const adj = this._vadjustment();
        return Boolean(
            adj && this._visibleTarget && !this._compactPill
            && this._turnViews.length > 0 && adj.upper > adj.page_size + 2,
        );
    }

    _flashEdgeBar() {
        if (!this._isScrollable())
            return;
        this._setEdgeBarShown(true, 120);
        if (this._edgeBarFadeId) {
            GLib.source_remove(this._edgeBarFadeId);
            this._edgeBarFadeId = 0;
        }
        this._edgeBarFadeId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1100, () => {
            this._edgeBarFadeId = 0;
            this._updateEdgeBarVisibility();
            return GLib.SOURCE_REMOVE;
        });
    }

    _updateEdgeBarVisibility() {
        const scrollable = this._isScrollable();
        const show = scrollable && (this._shell.hover || this._edgeBarFadeId !== 0);
        this._setEdgeBarShown(show, show ? 140 : 320);
    }

    _setEdgeBarShown(show, duration) {
        if (this._edgeBarVisible === show)
            return;
        this._edgeBarVisible = show;
        this._edgeBar.remove_all_transitions();
        this._edgeBar.ease({
            opacity: show ? 255 : 0,
            duration,
            mode: Clutter.AnimationMode.EASE_OUT_QUAD,
        });
    }

    _hideEdgeBarImmediate() {
        if (this._edgeBarFadeId) {
            GLib.source_remove(this._edgeBarFadeId);
            this._edgeBarFadeId = 0;
        }
        this._edgeBarVisible = false;
        this._edgeBar.remove_all_transitions();
        this._edgeBar.opacity = 0;
    }

    _paintEdgeBar() {
        const adj = this._vadjustment();
        if (!adj || adj.upper <= adj.page_size + 1)
            return;
        const cr = this._edgeBar.get_context();
        try {
            const [w, h] = this._edgeBar.get_surface_size();
            if (w <= 0 || h <= 0)
                return;
            const scale = St.ThemeContext.get_for_stage(global.stage).scale_factor;
            const inset = RADIUS * scale;
            const trackH = h - inset * 2;
            if (trackH <= 12 * scale)
                return;

            // The adjustment already includes the next lines while the shell is
            // still growing. Reveal that part of the thumb with the shell.
            const maxScroll = Math.max(1, adj.upper - adj.page_size);
            const page = Math.max(0, adj.page_size - Math.max(0, this._targetHeight - h));
            const ratio = page / (page + maxScroll);
            const thumbH = Math.min(trackH, Math.max(24 * scale, trackH * ratio));
            const progress = clamp(adj.value / maxScroll);
            const y1 = inset + progress * (trackH - thumbH);
            const y2 = y1 + thumbH;
            const edgeX = w - 1.5 * scale;

            // Soft luminous glow hugging the right inner edge of the card.
            cr.setLineCap(Cairo.LineCap.ROUND);
            cr.setLineWidth(5 * scale);
            cr.setSourceRGBA(0.54, 0.71, 0.97, 0.22);
            cr.moveTo(edgeX, y1);
            cr.lineTo(edgeX, y2);
            cr.stroke();

            // Crisp razor-thin 2px glowing border accent right along the edge.
            cr.setLineWidth(2 * scale);
            cr.setSourceRGBA(0.74, 0.85, 1.0, 0.78);
            cr.moveTo(edgeX, y1);
            cr.lineTo(edgeX, y2);
            cr.stroke();
        } finally {
            cr.$dispose();
        }
    }

    _scheduleAnchor() {
        if (this._anchorPaintId)
            return;
        // An idle can run before allocation, when container.y still reads as 0.
        // Coalesce streamed text and adjustment changes after layout, before paint.
        this._anchorPaintId = global.stage.connect('before-paint', () => {
            global.stage.disconnect(this._anchorPaintId);
            this._anchorPaintId = 0;
            this._applyAnchorOnce();
            this._updateMistOpacity();
        });
    }

    _applyAnchorOnce() {
        if (this._anchorTurnId === null || !this._visibleTarget || this._compactPill)
            return;
        const adj = this._vadjustment();
        const view = this._turnViews.at(-1);
        if (!adj || view?.id !== this._anchorTurnId) {
            this._anchorTurnId = null;
            return;
        }
        if (!view.container.has_allocation())
            return;
        const desiredTop = this._activeTurnTop();
        const maxScroll = Math.max(0, adj.upper - adj.page_size);
        const target = Math.min(desiredTop, maxScroll);

        if (Math.abs(adj.value - target) > 0.5)
            adj.value = target;

        // Release anchor once settled at the exact top of the new turn and streaming finished.
        if ((this._phase === 'ready' || this._phase === 'error')
            && Math.abs(adj.value - desiredTop) <= 1.5) {
            this._anchorTurnId = null;
        }
    }

    // Paint-size setup ONLY on init or monitor scale change (never during scroll or tick).
    _syncMistDimensions() {
        const scale = St.ThemeContext.get_for_stage(global.stage).scale_factor;
        if (scale === this._lastScale)
            return;
        this._lastScale = scale;
        this._topMist.set_height(Math.round(TOP_MIST_HEIGHT * scale));
        this._bottomMist.set_height(Math.round(BOTTOM_MIST_HEIGHT * scale));
        this._edgeBar.set_width(Math.round(10 * scale));
        this._pillOverlay.set_size(Math.round(PILL_WIDTH * scale), Math.round(PILL_HEIGHT * scale));
        this._topMist.queue_repaint();
        this._bottomMist.queue_repaint();
        this._edgeBar.queue_repaint();
    }

    // Pure opacity update — zero Cairo repaints, zero relayouts!
    _updateMistOpacity() {
        const adj = this._vadjustment();
        const scale = St.ThemeContext.get_for_stage(global.stage).scale_factor;
        let topTarget = 0;
        let bottomTarget = 0;

        if (adj && this._visibleTarget && !this._compactPill && this._turnViews.length > 0) {
            // Keep top completely clear whenever the active turn's question is docked at the top
            // so the question is never obscured by the top mist.
            const activeTop = this._activeTurnTop();
            if (Math.abs(adj.value - activeTop) <= 6 * scale)
                topTarget = 0;
            else if (adj.value > activeTop + 6 * scale)
                topTarget = smooth(6 * scale, 26 * scale, adj.value - activeTop);
            else
                topTarget = smooth(2 * scale, 20 * scale, adj.value);

            const remaining = Math.max(0, adj.upper - adj.page_size - adj.value);
            const streamingFloor = this._phase === 'streaming' ? 0.22 : 0;
            bottomTarget = Math.max(streamingFloor, smooth(2 * scale, 26 * scale, remaining));
        }

        if (Math.abs(topTarget - this._topMistTarget) > 0.02) {
            this._topMistTarget = topTarget;
            this._topMist.remove_all_transitions();
            this._topMist.ease({
                opacity: Math.round(255 * topTarget),
                duration: 120,
                mode: Clutter.AnimationMode.EASE_OUT_QUAD,
            });
        }
        if (Math.abs(bottomTarget - this._bottomMistTarget) > 0.02) {
            this._bottomMistTarget = bottomTarget;
            this._bottomMist.remove_all_transitions();
            this._bottomMist.ease({
                opacity: Math.round(255 * bottomTarget),
                duration: 120,
                mode: Clutter.AnimationMode.EASE_OUT_QUAD,
            });
        }
    }

    // Painted once at alpha 1.0; strictly clipped inside the card's 24px bottom rounded corners.
    _paintMist(area, isTop) {
        const cr = area.get_context();
        try {
            const [w, h] = area.get_surface_size();
            if (w <= 0 || h <= 0)
                return;
            const scale = St.ThemeContext.get_for_stage(global.stage).scale_factor;
            if (!isTop) {
                const r = Math.min(RADIUS * scale, w / 2, h);
                cr.moveTo(0, 0);
                cr.lineTo(w, 0);
                cr.lineTo(w, h - r);
                cr.arc(w - r, h - r, r, 0, Math.PI / 2);
                cr.lineTo(r, h);
                cr.arc(r, h - r, r, Math.PI / 2, Math.PI);
                cr.closePath();
                cr.clip();
            }

            const grad = new Cairo.LinearGradient(0, 0, 0, h);
            if (isTop) {
                grad.addColorStopRGBA(0.0, 0, 0, 0, 0.96);
                grad.addColorStopRGBA(0.50, 0, 0, 0, 0.45);
                grad.addColorStopRGBA(1.0, 0, 0, 0, 0.0);
            } else {
                grad.addColorStopRGBA(0.0, 0, 0, 0, 0.0);
                grad.addColorStopRGBA(0.35, 0, 0, 0, 0.30);
                grad.addColorStopRGBA(0.72, 0, 0, 0, 0.78);
                grad.addColorStopRGBA(1.0, 0, 0, 0, 1.0);
            }
            cr.setSource(grad);
            cr.rectangle(0, 0, w, h);
            cr.fill();
        } finally {
            cr.$dispose();
        }
    }

    _resetScrollTop() {
        const adj = this._vadjustment();
        if (adj)
            adj.value = 0;
    }

    // Called ONLY on state/content updates or monitor changes — NEVER inside _tick()!
    _measureTarget() {
        const monitor = Main.layoutManager.primaryMonitor;
        if (!monitor)
            return;
        const scale = St.ThemeContext.get_for_stage(global.stage).scale_factor;
        const width = Math.min(Math.round(CARD_WIDTH * scale), monitor.width - Math.round(32 * scale));
        const maxTotalHeight = Math.min(Math.round(460 * scale), Math.round(monitor.height * 0.48));
        const topPad = Math.round(15 * scale);
        // Overlay scrollbars take no width. A narrower measurement can add a
        // phantom line and force St to clamp the anchor upwards mid-stream.
        const contentWidth = Math.max(100, width - Math.round(2 * CARD_SIDE_PAD * scale));
        const errorH = this._errorLabel.visible
            ? Math.ceil(this._errorLabel.get_preferred_height(contentWidth)[1] + 22 * scale)
            : 0;
        const approvalH = this._approvalBar.visible
            ? Math.ceil(this._approvalBar.get_preferred_height(contentWidth)[1] + 8 * scale)
            : 0;
        const footerH = errorH + approvalH;
        const maxScrollHeight = Math.max(Math.round(56 * scale), maxTotalHeight - topPad - footerH);

        let latestVisibleH = 0;
        if (this._turnViews.length > 0) {
            const latestView = this._turnViews[this._turnViews.length - 1];
            const [, latestNat] = latestView.container.get_preferred_height(contentWidth);
            const dividerTrim = this._turnViews.length > 1
                ? Math.round((TURN_DIVIDER_PAD + TURN_DIVIDER_BORDER) * scale)
                : 0;
            latestVisibleH = Math.max(
                Math.round(32 * scale),
                Math.ceil(latestNat - dividerTrim + BOTTOM_PAD * scale),
            );
        }

        const scrollHeight = Math.min(latestVisibleH, maxScrollHeight);

        const totalH = Math.max(
            Math.round(PILL_HEIGHT * scale),
            Math.min(topPad + scrollHeight + footerH, maxTotalHeight),
        );

        this._targetWidth = width;
        this._targetHeight = totalH;

        // Keep inner layout pinned to exact target dimensions; _shell clips smoothly during spring motion.
        this._scrollStack.set_height(scrollHeight);
        this._inner.set_size(width, totalH);
    }

    _ensureAnimating() {
        if (!this._timeline.is_playing()) {
            this._previous = now();
            this._timeline.start();
        }
    }

    _syncLayout() {
        if (!this._shell.visible)
            return;
        this._syncMistDimensions();
        if (!this._compactPill)
            this._measureTarget();
        this._applyGeometry();
    }

    _tick() {
        const t = now();
        const dt = Math.min(0.033, Math.max(0.001, t - this._previous));
        this._previous = t;
        this._elapsed += dt;

        const scale = St.ThemeContext.get_for_stage(global.stage).scale_factor;
        const goalTop = (this._dictationPush ? DICTATION_PUSH_TOP : PILL_TOP) * scale;

        if (this._visibleTarget) {
            const pillW = PILL_WIDTH * scale;
            const pillH = PILL_HEIGHT * scale;
            const goalW = this._compactPill ? pillW : this._targetWidth;
            const goalH = this._compactPill ? pillH : this._targetHeight;

            // Tuned spring constants: snappy critically-damped contraction for follow-up pill,
            // slightly lush organic bloom when expanding into the card.
            const [wStiff, wDamp] = this._compactPill ? [310, 35] : [260, 30];
            const [hStiff, hDamp] = this._compactPill ? [310, 35] : [205, 27];
            [this._currentWidth, this._velWidth] = stepSpring(
                this._currentWidth, this._velWidth, goalW, wStiff, wDamp, dt,
            );
            [this._currentHeight, this._velHeight] = stepSpring(
                this._currentHeight, this._velHeight, goalH, hStiff, hDamp, dt,
            );
            [this._currentTop, this._velTop] = stepSpring(
                this._currentTop, this._velTop, goalTop, 240, 30, dt,
            );

            // Fade content out briskly when contracting to pill; reveal smoothly once expanded past 55% width.
            if (this._compactPill) {
                this._contentAlpha = Math.max(0, this._contentAlpha - dt / 0.095);
                const nearPill = smooth(285 * scale, 195 * scale, this._currentWidth);
                this._pillSymbolAlpha = Math.min(nearPill, this._pillSymbolAlpha + dt / 0.14);
                const wideGoal = this._pillMode === 'wave' ? 1 : 0;
                this._pillWide = clamp(this._pillWide + (wideGoal ? 1 : -1) * dt / 0.24);
                const response = 1 - Math.pow(0.7, dt / 0.016);
                this._levels = this._levels.map((v, i) => mix(v, this._targets[i], response));
                this._pillOverlay.show();
                this._pillOverlay.opacity = Math.round(255 * this._pillSymbolAlpha);
                this._pillOverlay.queue_repaint();
            } else {
                if (this._pillSymbolAlpha > 0) {
                    this._pillSymbolAlpha = Math.max(0, this._pillSymbolAlpha - dt / 0.08);
                    this._pillOverlay.opacity = Math.round(255 * this._pillSymbolAlpha);
                    this._pillOverlay.queue_repaint();
                    if (this._pillSymbolAlpha <= 0.01)
                        this._pillOverlay.hide();
                }
                const widthRatio = this._targetWidth > 0 ? this._currentWidth / this._targetWidth : 1;
                const geomReady = smooth(0.52, 0.90, widthRatio);
                this._contentAlpha = Math.min(geomReady, this._contentAlpha + dt / 0.18);
                if (geomReady >= 0.99)
                    this._contentAlpha = Math.min(1, this._contentAlpha + dt / 0.16);
            }

            this._applyGeometry();

            const keepAnimatingPill = this._compactPill || this._pillSymbolAlpha > 0.01;
            const settled = !keepAnimatingPill
                && this._contentAlpha >= 0.999
                && Math.abs(this._currentWidth - goalW) < 0.5
                && Math.abs(this._velWidth) < 2
                && Math.abs(this._currentHeight - goalH) < 0.5
                && Math.abs(this._velHeight) < 2
                && Math.abs(this._currentTop - goalTop) < 0.5
                && Math.abs(this._velTop) < 2;
            if (settled) {
                this._currentWidth = goalW;
                this._currentHeight = goalH;
                this._currentTop = goalTop;
                this._velWidth = this._velHeight = this._velTop = 0;
                this._applyGeometry();
                this._timeline.stop();
            }
            return;
        }

        // Closing: fade text out in place over 90ms, then launch full-card liquid return & big ripples.
        if (this._fadingOut) {
            this._contentAlpha = Math.max(0, this._contentAlpha - dt / 0.09);
            if (this._pillSymbolAlpha > 0) {
                this._pillSymbolAlpha = Math.max(0, this._pillSymbolAlpha - dt / 0.09);
                this._pillOverlay.opacity = Math.round(255 * this._pillSymbolAlpha);
                this._pillOverlay.queue_repaint();
            }
            this._applyGeometry();
            if (this._contentAlpha <= 0.01 && this._pillSymbolAlpha <= 0.01)
                this._beginAbsorb();
        }
    }

    _applyGeometry() {
        const monitor = Main.layoutManager.primaryMonitor;
        if (!monitor)
            return;
        const scale = St.ThemeContext.get_for_stage(global.stage).scale_factor;
        const clock = Main.panel.statusArea.dateMenu?.label_actor;
        const center = clock?.mapped
            ? clock.get_transformed_position()[0] + clock.get_transformed_size()[0] / 2
            : monitor.x + monitor.width / 2;
        const panel = Main.layoutManager.panelBox;
        const panelBottom = panel.visible ? panel.y + panel.height : monitor.y;

        const w = Math.max(1, Math.round(this._currentWidth));
        const h = Math.max(1, Math.round(this._currentHeight));
        const y = Math.round(panelBottom + this._currentTop);
        const x = Math.round(Math.max(
            monitor.x + 12 * scale,
            Math.min(center - w / 2, monitor.x + monitor.width - w - 12 * scale),
        ));

        this._shell.set_size(w, h);
        this._shell.set_position(x, y);
        this._inner.translation_x = Math.round((w - this._targetWidth) / 2);
        this._inner.opacity = Math.round(255 * clamp(this._contentAlpha));
    }

    destroy() {
        this._clearShots();
        this._releaseAnchor();
        this._hideEdgeBarImmediate();
        if (this._copyResetId) {
            GLib.source_remove(this._copyResetId);
            this._copyResetId = 0;
        }
        this._timeline.stop();
        this._timeline = null;
        this._absorbTimeline.stop();
        this._absorbTimeline = null;
        this._absorbArea.destroy();
        this._absorbArea = null;
        this._vadjustment()?.disconnectObject(this._shell);
        this._shell.destroy();
        this._shell = null;
    }
}
