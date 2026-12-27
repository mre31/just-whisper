use crate::{
    assistant::{Assistant, AssistantUpdate, Turn, screen},
    audio::{self, AudioBuffer, Capture},
    config::{AsrBackend, Config, HotkeyMode},
    diagnostics,
    gemini::{self, Session},
    images, mic_guard,
    noise::Processor,
    output,
    qwen::Qwen,
    residency::Resident,
    system_volume,
};
use anyhow::{Context, Result};
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc::{self, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

pub const IDLE: u8 = 0;
pub const RECORDING: u8 = 1;
pub const PROCESSING: u8 = 2;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AssistantCardState {
    pub visible: bool,
    pub phase: String,
    pub activity: String,
    pub turns: Vec<Turn>,
    pub tools_approved: bool,
    pub approval_id: Option<u64>,
    pub error: Option<String>,
}

impl Default for AssistantCardState {
    fn default() -> Self {
        Self {
            visible: false,
            phase: "hidden".into(),
            activity: String::new(),
            turns: Vec::new(),
            tools_approved: false,
            approval_id: None,
            error: None,
        }
    }
}

pub enum Event {
    Status(String),
    Error(String),
    Recording(Arc<Mutex<AudioBuffer>>),
    Processing,
    MicGuard(u64, mic_guard::State),
    Preview(u64, String),
    Done(String),
    Shortcut(String),
    ShortcutConfiguration {
        portal_supported: bool,
    },
    Backend(String),
    AssistantRecording {
        audio: Arc<Mutex<AudioBuffer>>,
        follow_up: bool,
    },
    AssistantTranscribing,
    AssistantCard(AssistantCardState),
}

#[derive(Clone, Copy)]
struct KeyPress {
    id: u64,
    at: Instant,
}

#[derive(Default)]
struct KeyState {
    last_id: u64,
    held: Option<KeyPress>,
}

impl KeyState {
    fn owns_phase(&self, dequeued: u64, take: Option<u64>) -> bool {
        self.last_id == take.unwrap_or(dequeued)
            && self.held.is_none_or(|press| Some(press.id) == take)
    }
}

enum Command {
    Start(KeyPress),
    Stop { press: u64, at: Instant },
    Cancel,
    DismissAssistant,
    AssistantDecision { id: u64, approve: bool },
    RevokeAssistant(u64),
    Configure(Config),
    Shutdown(Option<Sender<()>>),
}

#[derive(Clone)]
pub struct Controller {
    sender: Sender<Command>,
    pub phase: Arc<AtomicU8>,
    abort: Arc<AtomicBool>,
    live: Arc<AtomicBool>,
    pressed: Arc<AtomicBool>,
    assistant_enabled: Arc<AtomicBool>,
    keys: Arc<Mutex<KeyState>>,
    tap_max: Duration,
}

impl Controller {
    pub fn start(&self) -> bool {
        let mut keys = self.keys.lock().unwrap();
        if keys.held.is_some() {
            return false;
        }
        // Keep both edges of an admitted press, even while the engine handles
        // the previous take. Phase is for admission/display, not edge ownership.
        if self
            .phase
            .compare_exchange(IDLE, RECORDING, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
            && !self.live.load(Ordering::SeqCst)
        {
            trace!("press.busy");
            return false;
        }
        keys.last_id += 1;
        let press = KeyPress {
            id: keys.last_id,
            at: Instant::now(),
        };
        keys.held = Some(press);
        self.pressed.store(true, Ordering::SeqCst);
        trace!("press.queued");
        if self.sender.send(Command::Start(press)).is_ok() {
            true
        } else {
            keys.held = None;
            self.pressed.store(false, Ordering::SeqCst);
            self.phase.store(IDLE, Ordering::SeqCst);
            false
        }
    }
    pub fn stop(&self) {
        let mut keys = self.keys.lock().unwrap();
        let Some(press) = keys.held.take() else {
            return;
        };
        self.pressed.store(false, Ordering::SeqCst);
        let at = Instant::now();
        let short_tap = self.assistant_enabled.load(Ordering::SeqCst)
            && !self.tap_max.is_zero()
            && at.saturating_duration_since(press.at) <= self.tap_max;
        if !self.live.load(Ordering::SeqCst) {
            let next_phase = if short_tap { IDLE } else { PROCESSING };
            let _ = self.phase.compare_exchange(
                RECORDING,
                next_phase,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
        trace!("release.queued");
        let _ = self.sender.send(Command::Stop {
            press: press.id,
            at,
        });
    }
    pub fn cancel(&self) {
        trace!("abort.request");
        let mut keys = self.keys.lock().unwrap();
        keys.held = None;
        self.abort.store(true, Ordering::SeqCst);
        self.pressed.store(false, Ordering::SeqCst);
        let _ = self.sender.send(Command::Cancel);
    }
    pub fn revoke_assistant(&self, turn_id: u64) {
        let _ = self.sender.send(Command::RevokeAssistant(turn_id));
    }
    pub fn decide_assistant(&self, id: u64, approve: bool) {
        let _ = self.sender.send(Command::AssistantDecision { id, approve });
    }
    pub fn dismiss_assistant(&self) {
        let _ = self.sender.send(Command::DismissAssistant);
    }
    pub fn configure(&self, config: Config) {
        let live = config.asr_backend == AsrBackend::Gemini;
        let assistant = config.assistant_enabled;
        let _ = self.sender.send(Command::Configure(config));
        self.live.store(live, Ordering::SeqCst);
        self.assistant_enabled.store(assistant, Ordering::SeqCst);
    }
    #[cfg(test)]
    pub fn shutdown(&self) {
        self.request_shutdown(None);
    }

    pub fn shutdown_and_wait(&self) {
        let (done, stopped) = mpsc::channel();
        self.request_shutdown(Some(done));
        // A stuck PipeWire session must not prevent quitting. Unrestored
        // streams remain in the persisted recovery list for the next start.
        let _ = stopped.recv_timeout(Duration::from_millis(2800));
    }

    fn request_shutdown(&self, done: Option<Sender<()>>) {
        trace!("abort.request");
        let mut keys = self.keys.lock().unwrap();
        keys.held = None;
        self.abort.store(true, Ordering::SeqCst);
        self.pressed.store(false, Ordering::SeqCst);
        let _ = self.sender.send(Command::Shutdown(done));
    }
}

enum Model {
    Whisper(WhisperContext),
    Qwen(Qwen),
}

struct Loading {
    handle: Option<JoinHandle<Result<Model>>>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

impl Loading {
    fn new(
        work: impl FnOnce(Arc<std::sync::atomic::AtomicBool>) -> Result<Model> + Send + 'static,
    ) -> Self {
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = cancel.clone();
        Self {
            handle: Some(thread::spawn(move || work(flag))),
            cancel,
        }
    }
    fn is_finished(&self) -> bool {
        self.handle
            .as_ref()
            .is_none_or(|handle| handle.is_finished())
    }
}
impl Drop for Loading {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

fn load(config: &Config, events: &Sender<Event>) -> Loading {
    let path = config.model_path.clone();
    let use_gpu = config.use_gpu;
    let asr_backend = config.asr_backend;
    let events = events.clone();
    Loading::new(move |cancel| {
        let _ = events.send(Event::Status("Model yükleniyor…".into()));
        if asr_backend == AsrBackend::Qwen3 {
            let model = Qwen::load(&path, use_gpu, &cancel)?;
            let _ = events.send(Event::Backend(model.backend.clone()));
            let _ = events.send(Event::Status("Qwen3-ASR hazır".into()));
            return Ok(Model::Qwen(model));
        }
        let mut params = WhisperContextParameters::default();
        let backend = selected_backend(use_gpu);
        params.use_gpu(backend.is_some());
        if let Some((index, _)) = &backend {
            params.gpu_device(*index);
        }
        let ctx = WhisperContext::new_with_params(
            path.to_str().context("Model yolu UTF-8 olmalı")?,
            params,
        )
        .context("Whisper modeli yüklenemedi")?;
        let _ = events.send(Event::Backend(
            backend
                .map(|(_, name)| format!("GPU · {name} · Vulkan"))
                .unwrap_or_else(|| "CPU".into()),
        ));
        let _ = events.send(Event::Status("Model hazır".into()));
        Ok(Model::Whisper(ctx))
    })
}

fn selected_backend(use_gpu: bool) -> Option<(i32, String)> {
    if !use_gpu {
        return None;
    }
    #[cfg(feature = "vulkan")]
    {
        // Use the same registry and GPU order as whisper_backend_init_gpu.
        // These generic bindings are available without a system libclang.
        unsafe {
            prefer_discrete(
                (0..whisper_rs_sys::ggml_backend_dev_count()).filter_map(|index| {
                    let device = whisper_rs_sys::ggml_backend_dev_get(index);
                    let kind = whisper_rs_sys::ggml_backend_dev_type(device);
                    if kind != whisper_rs_sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_GPU
                        && kind
                            != whisper_rs_sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_IGPU
                    {
                        return None;
                    }
                    let name = std::ffi::CStr::from_ptr(
                        whisper_rs_sys::ggml_backend_dev_description(device),
                    )
                    .to_string_lossy();
                    Some((
                        kind == whisper_rs_sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_GPU,
                        name.into_owned(),
                    ))
                }),
            )
        }
    }
    #[cfg(not(feature = "vulkan"))]
    {
        None
    }
}

#[cfg(any(feature = "vulkan", test))]
fn prefer_discrete(devices: impl IntoIterator<Item = (bool, String)>) -> Option<(i32, String)> {
    devices
        .into_iter()
        .enumerate()
        .min_by_key(|(_, (discrete, _))| !discrete)
        .map(|(ordinal, (_, name))| (ordinal as i32, name))
}

fn finish_load(mut loader: Loading) -> Result<Model> {
    loader
        .handle
        .take()
        .unwrap()
        .join()
        .map_err(|_| anyhow::anyhow!("Model yükleme iş parçacığı durdu"))?
}

unsafe extern "C" fn should_abort(data: *mut std::ffi::c_void) -> bool {
    // state.full is synchronous; transcribe retains the Arc for the entire call.
    let flag = unsafe { &*data.cast::<std::sync::atomic::AtomicBool>() };
    flag.load(Ordering::SeqCst)
}

fn transcribe(
    model: &mut Model,
    config: &Config,
    samples: Vec<f32>,
    abort: Arc<std::sync::atomic::AtomicBool>,
) -> Result<String> {
    match model {
        Model::Whisper(ctx) => transcribe_whisper(ctx, config, samples, abort),
        Model::Qwen(ctx) => ctx.transcribe(&samples, &config.language, abort),
    }
}

fn transcribe_whisper(
    ctx: &WhisperContext,
    config: &Config,
    mut samples: Vec<f32>,
    abort: Arc<std::sync::atomic::AtomicBool>,
) -> Result<String> {
    // whisper.cpp requires at least one second. Pad short phrases without dropping the beginning.
    samples.resize(samples.len().max(audio::SAMPLE_RATE), 0.0);
    let mut state = ctx.create_state()?;
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    params.set_n_threads(
        thread::available_parallelism()
            .map(|n| n.get().min(8))
            .unwrap_or(4) as i32,
    );
    params.set_language(if config.language == "auto" {
        None
    } else {
        Some(&config.language)
    });
    params.set_translate(false);
    params.set_no_context(true);
    params.set_print_special(false);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    params.set_suppress_blank(true);
    // whisper-rs 0.16's safe abort wrapper stores a trait object but casts it as
    // the concrete closure. Use its C callback API with a stable AtomicBool.
    unsafe {
        params.set_abort_callback(Some(should_abort));
        params.set_abort_callback_user_data(Arc::as_ptr(&abort).cast_mut().cast());
    }
    state.full(params, &samples)?;
    drop(abort);
    let mut text = String::new();
    for segment in state.as_iter() {
        text.push_str(segment.to_str()?);
    }
    Ok(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

struct Pending {
    id: u64,
    released: Instant,
    progress: gemini::Progress,
    worker: JoinHandle<Result<String>>,
}

impl Pending {
    fn ready(&self) -> bool {
        self.worker.is_finished() || self.progress.expired(self.released)
    }
}

const MIN_HOLD_DURATION: Duration = Duration::from_secs(1);
// Assistant questions ignore accidental short presses just like dictation.
const ASSISTANT_MIN_HOLD: Duration = MIN_HOLD_DURATION;
const TAP_MAX_DURATION: Duration = Duration::from_millis(300);
const DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(350);
const DICTATION_REVEAL_DELAY: Duration = Duration::from_millis(160);
const MAX_ASSISTANT_TURNS: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureMode {
    Dictation,
    Assistant,
}

#[derive(Clone, Copy, Debug)]
struct Timing {
    min_hold: Duration,
    assistant_min_hold: Duration,
    tap_max: Duration,
    double_tap_window: Duration,
    reveal_delay: Duration,
}

impl Timing {
    fn production() -> Self {
        Self {
            min_hold: MIN_HOLD_DURATION,
            assistant_min_hold: ASSISTANT_MIN_HOLD,
            tap_max: TAP_MAX_DURATION,
            double_tap_window: DOUBLE_TAP_WINDOW,
            reveal_delay: DICTATION_REVEAL_DELAY,
        }
    }

    #[cfg(test)]
    fn dictation_only(min_hold: Duration) -> Self {
        Self {
            min_hold,
            assistant_min_hold: Duration::ZERO,
            tap_max: Duration::ZERO,
            double_tap_window: Duration::ZERO,
            reveal_delay: Duration::ZERO,
        }
    }
}

pub fn spawn(config: Config, events: Sender<Event>) -> Controller {
    spawn_with_timing(
        config,
        events,
        Capture::start,
        load,
        output::insert,
        Session::start,
        Assistant::spawn,
        Timing::production(),
    )
}

struct PasteJob {
    worker: JoinHandle<Event>,
    cancelled: bool,
}

#[cfg(test)]
fn spawn_with(
    config: Config,
    events: Sender<Event>,
    capture_audio: impl Fn() -> Result<Capture> + Send + 'static,
    load_model: impl Fn(&Config, &Sender<Event>) -> Loading + Send + 'static,
    insert_text: impl Fn(&str, &str, &dyn Fn() -> bool) -> Result<()> + Send + Sync + 'static,
    start_live: impl Fn(&Config, Arc<AtomicBool>) -> Session + Send + 'static,
) -> Controller {
    spawn_with_min_hold(
        config,
        events,
        capture_audio,
        load_model,
        insert_text,
        start_live,
        Duration::ZERO,
    )
}

#[cfg(test)]
fn spawn_with_min_hold(
    config: Config,
    events: Sender<Event>,
    capture_audio: impl Fn() -> Result<Capture> + Send + 'static,
    load_model: impl Fn(&Config, &Sender<Event>) -> Loading + Send + 'static,
    insert_text: impl Fn(&str, &str, &dyn Fn() -> bool) -> Result<()> + Send + Sync + 'static,
    start_live: impl Fn(&Config, Arc<AtomicBool>) -> Session + Send + 'static,
    min_hold: Duration,
) -> Controller {
    spawn_with_timing(
        config,
        events,
        capture_audio,
        load_model,
        insert_text,
        start_live,
        Assistant::spawn,
        Timing::dictation_only(min_hold),
    )
}

fn finish_interrupted_question(card: &mut AssistantCardState, events: &Sender<Event>) {
    if !card.visible {
        return;
    }
    if card.turns.is_empty() {
        *card = AssistantCardState::default();
    } else {
        card.phase = "ready".into();
        card.activity = "Asistan".into();
    }
    let _ = events.send(Event::AssistantCard(card.clone()));
}

fn handle_assistant_transcript(
    result: Result<String>,
    card: &mut AssistantCardState,
    next_turn_id: &mut u64,
    active_gen: &mut Option<u64>,
    assistant: &Assistant,
    config: &Config,
    events: &Sender<Event>,
) {
    match result {
        Ok(text) => {
            let question = text.trim().to_owned();
            if question.is_empty() {
                trace!("assistant.empty_question");
                if card.turns.is_empty() {
                    *card = AssistantCardState::default();
                    let _ = events.send(Event::AssistantCard(card.clone()));
                    let _ = events.send(Event::Done("Konuşma algılanmadı".into()));
                } else {
                    card.phase = "ready".into();
                    card.activity = "Konuşma algılanmadı".into();
                    card.error = None;
                    let _ = events.send(Event::AssistantCard(card.clone()));
                }
                return;
            }
            // A button and a spoken decision both resolve the original turn.
            // Consuming the ID here also makes double clicks harmless.
            let mut screen = None;
            if card.approval_id.take().is_some()
                && Assistant::is_pending_decision(&question)
                && let Some(turn) = card.turns.last_mut()
            {
                turn.answer.clear();
                turn.sources.clear();
            } else {
                if card.turns.len() >= MAX_ASSISTANT_TURNS {
                    card.turns.remove(0);
                }
                *next_turn_id += 1;
                let earlier: Vec<&str> = card
                    .turns
                    .iter()
                    .flat_map(|turn| [turn.question.as_str(), turn.answer.as_str()])
                    .collect();
                let wants_screen = screen::wants_screen(&question, &earlier);
                screen = wants_screen.then_some(*next_turn_id);
                card.turns.push(Turn {
                    id: *next_turn_id,
                    question: question.clone(),
                    answer: String::new(),
                    sources: Vec::new(),
                    screen: wants_screen,
                    images: Vec::new(),
                });
            }
            card.visible = true;
            card.phase = "thinking".into();
            card.activity = "Düşünüyor…".into();
            card.error = None;
            let _ = events.send(Event::AssistantCard(card.clone()));
            let _ = events.send(Event::Status("Asistan yanıtlıyor…".into()));
            *active_gen = Some(assistant.ask(
                question,
                screen,
                &config.assistant_model,
                &config.assistant_effort,
            ));
        }
        Err(error) => {
            trace!("assistant.stt_failed");
            card.visible = true;
            card.phase = "error".into();
            card.activity = "Hata".into();
            card.error = Some(format!("{error:#}"));
            let _ = events.send(Event::AssistantCard(card.clone()));
            let _ = events.send(Event::Error(format!("{error:#}")));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_with_timing(
    config: Config,
    events: Sender<Event>,
    capture_audio: impl Fn() -> Result<Capture> + Send + 'static,
    load_model: impl Fn(&Config, &Sender<Event>) -> Loading + Send + 'static,
    insert_text: impl Fn(&str, &str, &dyn Fn() -> bool) -> Result<()> + Send + Sync + 'static,
    start_live: impl Fn(&Config, Arc<AtomicBool>) -> Session + Send + 'static,
    spawn_assistant: impl FnOnce(Sender<AssistantUpdate>) -> Assistant + Send + 'static,
    timing: Timing,
) -> Controller {
    spawn_with_guard(
        config,
        events,
        capture_audio,
        load_model,
        insert_text,
        start_live,
        spawn_assistant,
        timing,
        mic_guard::worker,
    )
}

#[allow(clippy::too_many_arguments)]
fn spawn_with_guard(
    mut config: Config,
    events: Sender<Event>,
    capture_audio: impl Fn() -> Result<Capture> + Send + 'static,
    load_model: impl Fn(&Config, &Sender<Event>) -> Loading + Send + 'static,
    insert_text: impl Fn(&str, &str, &dyn Fn() -> bool) -> Result<()> + Send + Sync + 'static,
    start_live: impl Fn(&Config, Arc<AtomicBool>) -> Session + Send + 'static,
    spawn_assistant: impl FnOnce(Sender<AssistantUpdate>) -> Assistant + Send + 'static,
    timing: Timing,
    spawn_guard: impl FnOnce(Sender<Event>) -> mic_guard::Control + Send + 'static,
) -> Controller {
    let (sender, receiver) = mpsc::channel();
    let phase = Arc::new(AtomicU8::new(IDLE));
    let abort = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pressed = Arc::new(AtomicBool::new(false));
    let keys = Arc::new(Mutex::new(KeyState::default()));
    let controller = Controller {
        pressed: pressed.clone(),
        sender,
        phase: phase.clone(),
        abort: abort.clone(),
        live: Arc::new(AtomicBool::new(config.asr_backend == AsrBackend::Gemini)),
        assistant_enabled: Arc::new(AtomicBool::new(config.assistant_enabled)),
        keys: keys.clone(),
        tap_max: timing.tap_max,
    };
    thread::spawn(move || {
        let mut capture: Option<Capture> = None;
        let mut capture_press: Option<KeyPress> = None;
        // Older takes may finish after another press was admitted. Do not let
        // their finish path reset admission for the newer press.
        let newest_dequeued = std::cell::Cell::new(0);
        let settle_phase = |new_phase, take_press| {
            let keys = keys.lock().unwrap();
            if keys.owns_phase(newest_dequeued.get(), take_press) {
                phase.store(new_phase, Ordering::SeqCst);
            }
        };
        let mut capture_mode = CaptureMode::Dictation;
        let mut capture_revealed = true;
        let mut pending_tap: Option<Instant> = None;
        let mut live: Option<Session> = None;
        let mut next_id = 0;
        let mut last_audio = (0, Instant::now());
        let mut pending = VecDeque::<Pending>::new();
        let mut pending_assistant_stt: Option<Pending> = None;
        let mut pasting: Option<PasteJob> = None;
        let volume = system_volume::worker(events.clone());
        let mic_guard = spawn_guard(events.clone());
        let mut guarded = None;
        let start_guard = |guarded: &mut Option<u64>, take| {
            if guarded.replace(take) != Some(take) {
                let _ = events.send(Event::MicGuard(take, mic_guard::State::Preparing));
                mic_guard.set(take);
            }
        };
        let stop_guard = |guarded: &mut Option<u64>| {
            if let Some(take) = guarded.take() {
                mic_guard.set(0);
                let _ = events.send(Event::MicGuard(take, mic_guard::State::Off));
            }
        };
        let mut live_abort = Arc::new(AtomicBool::new(false));
        let mut resident = Resident::<Model>::default();
        let mut loading: Option<Loading> = None;
        let mut noise = Processor::default();
        let (assistant_tx, assistant_rx) = mpsc::channel();
        // Finished image downloads: (turn ID, URL, pixels).
        let (image_tx, image_rx) = mpsc::channel::<(u64, String, Result<images::Pixels>)>();
        images::clear();
        let assistant = spawn_assistant(assistant_tx);
        let mut assistant_card = AssistantCardState::default();
        let mut active_assistant_gen: Option<u64> = None;
        let mut next_turn_id: u64 = 0;
        let status = events.clone();
        let stopping = abort.clone();
        let deliver = Arc::new(
            move |result: Result<String>, shortcut: &str, cancelled: &AtomicBool| {
                let ready = || {
                    while pressed.load(Ordering::SeqCst)
                        && !cancelled.load(Ordering::SeqCst)
                        && !stopping.load(Ordering::SeqCst)
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    !cancelled.load(Ordering::SeqCst) && !stopping.load(Ordering::SeqCst)
                };
                match result {
                    _ if cancelled.load(Ordering::SeqCst) => Event::Done("İptal edildi".into()),
                    Ok(text) if text.is_empty() => {
                        trace!("result.empty");
                        Event::Done("Konuşma algılanmadı".into())
                    }
                    Ok(text) => {
                        trace!("paste.start");
                        let _ = status.send(Event::Status("Aktif alana yazılıyor…".into()));
                        let result = insert_text(&text, shortcut, &ready);
                        trace!(
                            "paste.end ok={} cancelled={}",
                            result.is_ok(),
                            cancelled.load(Ordering::SeqCst)
                        );
                        match result {
                            Ok(()) => Event::Done(text),
                            Err(e) => Event::Error(format!("{e:#}")),
                        }
                    }
                    Err(e) => {
                        trace!("result.failed");
                        Event::Error(format!("{e:#}"))
                    }
                }
            },
        );
        if config.asr_backend != AsrBackend::Gemini
            && !config.load_on_press
            && config.validate().is_ok()
        {
            loading = Some(load_model(&config, &events));
        }
        loop {
            // Reap eager loading so failures appear even without pressing the shortcut.
            if capture.is_none() && loading.as_ref().is_some_and(|h| h.is_finished()) {
                match finish_load(loading.take().unwrap()) {
                    Ok(ctx) => {
                        resident.insert(ctx, Instant::now());
                    }
                    Err(e) => {
                        let _ = events.send(Event::Error(format!("{e:#}")));
                    }
                }
            }
            // Drain live streaming updates from the assistant worker. Coalesce
            // rapid text deltas within a single tick, and ignore stale updates
            // while a follow-up recording or transcription is in flight.
            let assistant_recording_or_stt = (capture.is_some()
                && capture_mode == CaptureMode::Assistant)
                || pending_assistant_stt.is_some();
            let mut delta_dirty = false;
            while let Ok(update) = assistant_rx.try_recv() {
                // Access belongs to the chat, not to the streamed answer. An
                // interrupted follow-up must not hide an actual grant or revocation.
                if let AssistantUpdate::ToolAccess { chat_id, approved } = update {
                    if chat_id == assistant.chat_id() && assistant_card.tools_approved != approved {
                        assistant_card.tools_approved = approved;
                        let _ = events.send(Event::AssistantCard(assistant_card.clone()));
                    }
                    continue;
                }
                if assistant_recording_or_stt {
                    continue;
                }
                match update {
                    AssistantUpdate::Activity { generation, text }
                        if Some(generation) == active_assistant_gen =>
                    {
                        // A tool can run after the model has already streamed text.
                        assistant_card.phase = "thinking".into();
                        assistant_card.activity = text;
                        delta_dirty = false;
                        let _ = events.send(Event::AssistantCard(assistant_card.clone()));
                    }
                    AssistantUpdate::Delta { generation, text }
                        if Some(generation) == active_assistant_gen =>
                    {
                        if let Some(turn) = assistant_card.turns.last_mut() {
                            turn.answer = text;
                        }
                        assistant_card.phase = "streaming".into();
                        assistant_card.activity = "Yanıtlıyor…".into();
                        delta_dirty = true;
                    }
                    AssistantUpdate::Done {
                        generation,
                        approval_required,
                        answer,
                        sources,
                    } if Some(generation) == active_assistant_gen => {
                        if let Some(turn) = assistant_card.turns.last_mut() {
                            turn.images = images::wanted(&answer)
                                .into_iter()
                                .map(|url| {
                                    let tx = image_tx.clone();
                                    let (id, key) = (turn.id, url.clone());
                                    thread::spawn(move || {
                                        let _ = tx.send((id, key.clone(), images::fetch(&key)));
                                    });
                                    images::CardImage::loading(url)
                                })
                                .collect();
                            turn.answer = answer;
                            turn.sources = sources;
                        }
                        assistant_card.approval_id = approval_required.then_some(generation);
                        assistant_card.phase = "ready".into();
                        assistant_card.activity = "Asistan".into();
                        assistant_card.error = None;
                        delta_dirty = false;
                        let _ = events.send(Event::AssistantCard(assistant_card.clone()));
                    }
                    AssistantUpdate::Error {
                        generation,
                        message,
                    } if Some(generation) == active_assistant_gen => {
                        assistant_card.phase = "error".into();
                        assistant_card.activity = "Hata".into();
                        assistant_card.error = Some(message);
                        delta_dirty = false;
                        let _ = events.send(Event::AssistantCard(assistant_card.clone()));
                    }
                    _ => {}
                }
            }
            while let Ok((id, url, result)) = image_rx.try_recv() {
                let image = assistant_card
                    .turns
                    .iter_mut()
                    .filter(|turn| turn.id == id)
                    .flat_map(|turn| turn.images.iter_mut())
                    .find(|image| image.url == url && image.state == images::ImageState::Loading);
                match image {
                    Some(image) => {
                        image.resolve(result);
                        delta_dirty = true;
                    }
                    // The chat closed or the turn scrolled away meanwhile.
                    None => {
                        let current = assistant_card.turns.iter().flat_map(|turn| &turn.images);
                        if let Ok(pixels) = result
                            && !images::in_use(current, &pixels.path)
                        {
                            let _ = std::fs::remove_file(pixels.path);
                        }
                    }
                }
            }
            if delta_dirty {
                let _ = events.send(Event::AssistantCard(assistant_card.clone()));
            }
            // Reap finished paste workers without blocking the command loop.
            // Canceled workers are retained until exit so two clipboard writes
            // can never overlap, while their stale outcomes are discarded.
            if pasting.as_ref().is_some_and(|job| job.worker.is_finished()) {
                let job = pasting.take().unwrap();
                let outcome = job
                    .worker
                    .join()
                    .unwrap_or_else(|_| Event::Error("Yapıştırma işlemi durdu".into()));
                if !job.cancelled {
                    if capture.is_none() && pending.is_empty() && pending_assistant_stt.is_none() {
                        settle_phase(IDLE, None);
                        let _ = events.send(outcome);
                    } else if let Event::Error(_) = outcome {
                        let _ = events.send(outcome);
                    }
                }
            }
            if resident.expire(
                &config,
                Instant::now(),
                capture.is_some() || phase.load(Ordering::SeqCst) != IDLE,
            ) {
                let _ = events.send(Event::Backend("Model bellekten çıkarıldı".into()));
            }
            let command = match receiver.recv_timeout(Duration::from_millis(30)) {
                Ok(c) => c,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // Single short tap without a second press dismisses the open assistant card.
                    let dismiss = capture.is_none()
                        && pending_tap
                            .take_if(|at| at.elapsed() >= timing.double_tap_window)
                            .is_some()
                        && assistant_card.visible;
                    if dismiss {
                        trace!("assistant.single_tap_dismiss");
                        let _ = events.send(Event::Status("Asistan kapatıldı".into()));
                        Command::DismissAssistant
                    } else if let Some(recording) = &capture {
                        if !capture_revealed
                            && capture_press.is_some_and(|press| {
                                press.at.elapsed() >= timing.reveal_delay
                                    && keys
                                        .lock()
                                        .unwrap()
                                        .held
                                        .is_some_and(|held| held.id == press.id)
                            })
                            && !recording.buffer.lock().unwrap().finished
                        {
                            capture_revealed = true;
                            if config.mute_other_apps {
                                start_guard(&mut guarded, next_id);
                            }
                            let _ = events.send(Event::Recording(recording.buffer.clone()));
                            if config.asr_backend == AsrBackend::Gemini {
                                live = Some(start_live(&config, live_abort.clone()));
                            } else if resident.model.is_none() && loading.is_none() {
                                loading = Some(load_model(&config, &events));
                            }
                            let _ = volume.send((next_id, config.system_volume_percent));
                        }
                        let data = recording.buffer.lock().unwrap();
                        if !data.finished {
                            if data.samples.len() != last_audio.0 {
                                last_audio = (data.samples.len(), Instant::now());
                            } else if last_audio.1.elapsed() > Duration::from_secs(2) {
                                trace!("mic.stalled samples={}", last_audio.0);
                                last_audio.1 = Instant::now();
                            }
                            if let Some(session) = &mut live {
                                session.feed(&data.samples);
                                if let Some(text) = session.progress.preview() {
                                    let _ = events.send(Event::Preview(next_id, text));
                                }
                            }
                            continue;
                        }
                        // Only the engine knows which capture this EOF belongs to.
                        // A delayed GTK frame must never stop the next recording.
                        trace!("capture.auto_stop");
                        Command::Stop {
                            press: capture_press.unwrap().id,
                            at: Instant::now(),
                        }
                    } else {
                        if let Some(stt) = &pending_assistant_stt {
                            if stt.id == next_id
                                && let Some(text) = stt.progress.preview()
                            {
                                let _ = events.send(Event::Preview(next_id, text));
                            }
                            if stt.ready() {
                                let Pending {
                                    id,
                                    worker,
                                    progress,
                                    ..
                                } = pending_assistant_stt.take().unwrap();
                                diagnostics::set_take(id);
                                let result = if worker.is_finished() {
                                    gemini::join(worker)
                                } else {
                                    progress.result()
                                };
                                let active_paste =
                                    pasting.as_ref().is_some_and(|job| !job.cancelled);
                                if pending.is_empty() && !active_paste {
                                    settle_phase(IDLE, None);
                                    let _ = events.send(Event::Done(String::new()));
                                }
                                handle_assistant_transcript(
                                    result,
                                    &mut assistant_card,
                                    &mut next_turn_id,
                                    &mut active_assistant_gen,
                                    &assistant,
                                    &config,
                                    &events,
                                );
                            }
                        }
                        // Only the head can paste. Never wait for a server, clipboard
                        // owner or key injector on the microphone command loop.
                        // Only the latest take owns the preview. Pasting still
                        // follows recording order, independently of UI updates.
                        if let Some(last) = pending.back()
                            && last.id == next_id
                            && let Some(text) = last.progress.preview()
                        {
                            let _ = events.send(Event::Preview(next_id, text));
                        }
                        if pasting.is_none() && pending.front().is_some_and(Pending::ready) {
                            let Pending {
                                id,
                                released: at,
                                worker,
                                progress,
                            } = pending.pop_front().unwrap();
                            let insert = deliver.clone();
                            let shortcut = config.paste_shortcut.clone();
                            let cancel = live_abort.clone();
                            pasting = Some(PasteJob {
                                worker: thread::spawn(move || {
                                    diagnostics::set_take(id);
                                    trace!(
                                        "queue.head elapsed_ms={} ready={}",
                                        at.elapsed().as_millis(),
                                        worker.is_finished()
                                    );
                                    let result = if worker.is_finished() {
                                        gemini::join(worker)
                                    } else {
                                        progress.result()
                                    };
                                    insert(result, &shortcut, &cancel)
                                }),
                                cancelled: false,
                            });
                        }
                        continue;
                    }
                }
                Err(_) => break,
            };
            let reset_chat = match &command {
                Command::DismissAssistant => true,
                Command::Configure(next) => {
                    (!next.assistant_enabled && config.assistant_enabled)
                        || next.assistant_model != config.assistant_model
                        || next.assistant_effort != config.assistant_effort
                }
                _ => false,
            };
            if reset_chat {
                pending_tap = None;
                active_assistant_gen = None;
                assistant.reset();
                // A late transcript (including inline approval) must not reopen
                // a dismissed chat or authorize an action in the next one.
                let recording = capture_mode == CaptureMode::Assistant && capture.is_some();
                let mut dismissed_press = None;
                if recording {
                    dismissed_press = capture_press.take().map(|key| key.id);
                    capture_mode = CaptureMode::Dictation;
                    live = None;
                    if let Some(mut recording) = capture.take() {
                        recording.request_stop();
                        stop_guard(&mut guarded);
                        thread::spawn(move || drop(recording));
                    }
                    let _ = volume.send((next_id, 100));
                }
                if (pending_assistant_stt.take().is_some() || recording)
                    && capture.is_none()
                    && pending.is_empty()
                    && pasting.is_none()
                {
                    settle_phase(IDLE, dismissed_press);
                    let _ = events.send(Event::Done(String::new()));
                }
                if assistant_card.visible {
                    trace!("assistant.dismiss");
                    assistant_card = AssistantCardState::default();
                    let _ = events.send(Event::AssistantCard(assistant_card.clone()));
                    images::clear();
                }
            }
            match command {
                Command::Shutdown(done) => {
                    live_abort.store(true, Ordering::SeqCst);
                    if let Some(mut recording) = capture.take() {
                        recording.request_stop();
                        thread::spawn(move || drop(recording));
                    }
                    let _ = volume.send((next_id, 100));
                    assistant.shutdown();
                    mic_guard.close();
                    if let Some(done) = done {
                        let _ = done.send(());
                    }
                    break;
                }
                Command::DismissAssistant => {}
                Command::RevokeAssistant(id) => {
                    if assistant_card.visible
                        && assistant_card.tools_approved
                        && !assistant_recording_or_stt
                        && assistant_card
                            .turns
                            .last()
                            .is_some_and(|turn| turn.id == id)
                    {
                        handle_assistant_transcript(
                            Ok("Yetkileri geri alıyorum".into()),
                            &mut assistant_card,
                            &mut next_turn_id,
                            &mut active_assistant_gen,
                            &assistant,
                            &config,
                            &events,
                        );
                    }
                }
                Command::AssistantDecision { id, approve } => {
                    if assistant_card.visible
                        && assistant_card.phase == "ready"
                        && assistant_card.approval_id == Some(id)
                    {
                        let decision = if approve { "Onaylıyorum" } else { "Reddet" };
                        handle_assistant_transcript(
                            Ok(decision.into()),
                            &mut assistant_card,
                            &mut next_turn_id,
                            &mut active_assistant_gen,
                            &assistant,
                            &config,
                            &events,
                        );
                    }
                }
                Command::Configure(next) => {
                    let changed = next.model_path != config.model_path
                        || next.use_gpu != config.use_gpu
                        || next.asr_backend != config.asr_backend;
                    if changed {
                        resident.clear();
                        // Dropping a JoinHandle detaches loading. Do not delay a new
                        // microphone capture while an obsolete model finishes I/O.
                        loading = None;
                    }
                    if !config.load_on_press && next.load_on_press {
                        resident.finish_use(Instant::now());
                    }
                    trace!(
                        "config.apply backend={:?} noise={} hotkey={:?} assistant={}",
                        next.asr_backend,
                        next.noise_reduction,
                        next.hotkey_mode,
                        next.assistant_enabled
                    );
                    config = next;
                    if !config.mute_other_apps {
                        stop_guard(&mut guarded);
                    } else if capture.is_some() && capture_revealed {
                        start_guard(&mut guarded, next_id);
                    }
                    if !config.noise_reduction {
                        noise.release();
                    }
                    if config.asr_backend != AsrBackend::Gemini
                        && !config.load_on_press
                        && resident.model.is_none()
                        && loading.is_none()
                        && config.validate().is_ok()
                    {
                        loading = Some(load_model(&config, &events));
                    }
                }
                Command::Start(press) => {
                    newest_dequeued.set(press.id);
                    let at = press.at;
                    if capture.is_some() {
                        trace!("capture.duplicate");
                        continue;
                    }
                    let is_double_tap = config.assistant_enabled
                        && timing.double_tap_window > Duration::ZERO
                        && pending_tap.is_some_and(|since| {
                            at.saturating_duration_since(since) <= timing.double_tap_window
                        });
                    pending_tap = None;
                    let mode = if is_double_tap {
                        CaptureMode::Assistant
                    } else {
                        CaptureMode::Dictation
                    };
                    if config.asr_backend == AsrBackend::Gemini {
                        settle_phase(RECORDING, Some(press.id));
                    }
                    next_id += 1;
                    last_audio = (0, Instant::now());
                    diagnostics::set_take(next_id);
                    trace!(
                        "capture.start queue_ms={} pending={} pasting={} backend={:?} mode={:?}",
                        at.elapsed().as_millis(),
                        pending.len(),
                        pasting.is_some(),
                        config.asr_backend,
                        mode
                    );
                    abort.store(false, Ordering::SeqCst);
                    let result = config.validate().and_then(|_| capture_audio());
                    match result {
                        Ok(recording) => {
                            capture_mode = mode;
                            capture_press = Some(press);
                            if mode == CaptureMode::Assistant {
                                capture_revealed = true;
                                if config.mute_other_apps
                                    && keys
                                        .lock()
                                        .unwrap()
                                        .held
                                        .is_some_and(|held| held.id == press.id)
                                {
                                    start_guard(&mut guarded, next_id);
                                }
                                let follow_up = assistant_card.visible;
                                assistant
                                    .prewarm(&config.assistant_model, &config.assistant_effort);
                                let _ = events.send(Event::AssistantRecording {
                                    audio: recording.buffer.clone(),
                                    follow_up,
                                });
                                if follow_up {
                                    // Stop previous-generation streaming updates from overwriting
                                    // the compact follow-up listening pill.
                                    active_assistant_gen = None;
                                    assistant_card.phase = "listening".into();
                                    assistant_card.activity = "Dinliyor…".into();
                                    assistant_card.error = None;
                                    let _ =
                                        events.send(Event::AssistantCard(assistant_card.clone()));
                                }
                                if config.asr_backend == AsrBackend::Gemini {
                                    live = Some(start_live(&config, live_abort.clone()));
                                } else if resident.model.is_none() && loading.is_none() {
                                    loading = Some(load_model(&config, &events));
                                }
                                let _ = volume.send((next_id, config.system_volume_percent));
                            } else if (config.assistant_enabled
                                || config.hotkey_mode == HotkeyMode::RightAlt)
                                && timing.reveal_delay > Duration::ZERO
                            {
                                // Briefly buffer audio without any desktop side-effects.
                                // Taps and AltGr typing must not mute a call or blink the overlay.
                                capture_revealed = false;
                            } else {
                                capture_revealed = true;
                                // Start capture BEFORE launching model I/O. Every sample is retained.
                                if config.mute_other_apps
                                    && keys
                                        .lock()
                                        .unwrap()
                                        .held
                                        .is_some_and(|held| held.id == press.id)
                                {
                                    start_guard(&mut guarded, next_id);
                                }
                                let _ = events.send(Event::Recording(recording.buffer.clone()));
                                if config.asr_backend == AsrBackend::Gemini {
                                    live = Some(start_live(&config, live_abort.clone()));
                                } else if resident.model.is_none() && loading.is_none() {
                                    loading = Some(load_model(&config, &events));
                                }
                                let _ = volume.send((next_id, config.system_volume_percent));
                            }
                            capture = Some(recording);
                        }
                        Err(e) => {
                            trace!("capture.failed");
                            stop_guard(&mut guarded);
                            let active_paste = pasting.as_ref().is_some_and(|job| !job.cancelled);
                            settle_phase(
                                if pending.is_empty()
                                    && pending_assistant_stt.is_none()
                                    && !active_paste
                                {
                                    IDLE
                                } else {
                                    PROCESSING
                                },
                                Some(press.id),
                            );
                            let _ = events.send(Event::Error(format!("{e:#}")));
                        }
                    }
                }
                Command::Cancel => {
                    pending_tap = None;
                    let was_silent = capture.is_some()
                        && capture_mode == CaptureMode::Dictation
                        && !capture_revealed
                        && pending.is_empty()
                        && pending_assistant_stt.is_none()
                        && pasting.as_ref().is_none_or(|job| job.cancelled);
                    let was_assistant_recording =
                        capture.is_some() && capture_mode == CaptureMode::Assistant;
                    live_abort.store(true, Ordering::SeqCst);
                    live_abort = Arc::new(AtomicBool::new(false));
                    live = None;
                    let interrupted_stt = pending_assistant_stt.take().is_some();
                    let was_recording = capture.is_some();
                    capture_press = None;
                    capture_mode = CaptureMode::Dictation;
                    capture_revealed = true;
                    if let Some(mut recording) = capture.take() {
                        recording.request_stop();
                        stop_guard(&mut guarded);
                        let id = next_id;
                        thread::spawn(move || {
                            diagnostics::set_take(id);
                            drop(recording);
                        });
                    }
                    let _ = volume.send((next_id, 100));
                    if config.load_on_press {
                        loading = None;
                    }
                    resident.finish_use(Instant::now());
                    // A stale Cancel must not reset the phase of a take whose
                    // Start is still queued behind it; that take would then
                    // ignore its own release and record until the time limit.
                    trace!(
                        "capture.cancel active={was_recording} pending={} silent={was_silent}",
                        pending.len()
                    );
                    let active_paste = pasting.as_ref().is_some_and(|job| !job.cancelled);
                    if let Some(job) = &mut pasting {
                        // Keep the canceled worker tracked until it exits so a
                        // subsequent paste cannot race with its in-flight wl-copy.
                        job.cancelled = true;
                    }
                    if was_recording || interrupted_stt || !pending.is_empty() || active_paste {
                        pending.clear();
                        settle_phase(IDLE, None);
                    }
                    if was_assistant_recording || interrupted_stt {
                        finish_interrupted_question(&mut assistant_card, &events);
                    }
                    if !was_silent {
                        let _ = events.send(Event::Done("Kayıt iptal edildi".into()));
                    }
                }
                Command::Stop { press, at } => {
                    if !capture_press.is_some_and(|current| current.id == press) {
                        trace!("release.stale");
                        continue;
                    }
                    let Some(mut recording) = capture.take() else {
                        trace!("release.ignored");
                        continue;
                    };
                    let mode = capture_mode;
                    let revealed = capture_revealed;
                    capture_mode = CaptureMode::Dictation;
                    capture_revealed = true;
                    let started = capture_press.take().map(|press| press.at);
                    let min_hold = if mode == CaptureMode::Assistant {
                        timing.assistant_min_hold
                    } else {
                        timing.min_hold
                    };
                    let held = started
                        .map(|since| at.saturating_duration_since(since))
                        .unwrap_or(min_hold);
                    let has_capture_error = recording.buffer.lock().unwrap().error.is_some();
                    trace!(
                        "capture.release queue_ms={} held_ms={} mode={:?}",
                        at.elapsed().as_millis(),
                        held.as_millis(),
                        mode
                    );
                    recording.request_stop();
                    stop_guard(&mut guarded);
                    if revealed {
                        let _ = volume.send((next_id, 100));
                    }
                    if !has_capture_error && held < min_hold {
                        trace!("capture.short held_ms={} mode={:?}", held.as_millis(), mode);
                        // Drop only this take's live session so earlier pending takes survive.
                        drop(live.take());
                        let id = next_id;
                        thread::spawn(move || {
                            diagnostics::set_take(id);
                            drop(recording);
                        });
                        if config.load_on_press {
                            loading = None;
                        }
                        resident.finish_use(Instant::now());
                        let is_clean_tap = mode == CaptureMode::Dictation
                            && config.assistant_enabled
                            && timing.tap_max > Duration::ZERO
                            && held <= timing.tap_max;
                        if is_clean_tap {
                            pending_tap = Some(at);
                        }
                        if mode == CaptureMode::Assistant {
                            finish_interrupted_question(&mut assistant_card, &events);
                        }
                        let active_paste = pasting.as_ref().is_some_and(|job| !job.cancelled);
                        if pending.is_empty() && pending_assistant_stt.is_none() && !active_paste {
                            settle_phase(IDLE, Some(press));
                            if !is_clean_tap {
                                let _ = events.send(Event::Done("Kayıt çok kısa".into()));
                            } else if revealed {
                                let _ = events.send(Event::Done(String::new()));
                            }
                        } else {
                            settle_phase(PROCESSING, Some(press));
                            if !is_clean_tap || revealed {
                                let _ = events.send(Event::Processing);
                            }
                        }
                        continue;
                    }
                    // If a long hold was released before reveal_delay fired (unlikely in prod),
                    // ensure live/loading is initialized cleanly.
                    if !revealed {
                        if config.asr_backend == AsrBackend::Gemini && live.is_none() {
                            live = Some(start_live(&config, live_abort.clone()));
                        } else if config.asr_backend != AsrBackend::Gemini
                            && resident.model.is_none()
                            && loading.is_none()
                        {
                            loading = Some(load_model(&config, &events));
                        }
                    }
                    settle_phase(PROCESSING, Some(press));
                    if mode == CaptureMode::Assistant {
                        let _ = events.send(Event::AssistantTranscribing);
                        assistant_card.visible = true;
                        assistant_card.phase = "transcribing".into();
                        assistant_card.activity = "Soru çözümleniyor…".into();
                        assistant_card.error = None;
                        let _ = events.send(Event::AssistantCard(assistant_card.clone()));
                    } else {
                        let _ = events.send(Event::Processing);
                    }
                    if let Some(session) = live.take() {
                        let progress = session.progress.clone();
                        let id = next_id;
                        let worker = thread::spawn(move || {
                            diagnostics::set_take(id);
                            let samples = recording.finish()?;
                            session.finish(&samples)
                        });
                        if mode == CaptureMode::Assistant {
                            pending_assistant_stt = Some(Pending {
                                id,
                                released: at,
                                progress,
                                worker,
                            });
                            trace!("assistant.live_stt_queued");
                        } else {
                            pending.push_back(Pending {
                                id,
                                released: at,
                                progress,
                                worker,
                            });
                            trace!("queue.add depth={}", pending.len());
                        }
                        continue;
                    }
                    let result: Result<String> = (|| {
                        let samples = recording.finish()?;
                        anyhow::ensure!(
                            config.asr_backend != AsrBackend::Gemini,
                            "Kayıt sırasında model değişti. Yeniden deneyin."
                        );

                        if config.noise_reduction
                            && audio::has_speech(&samples, audio::CAPTURE_RATE)
                        {
                            let _ = events.send(Event::Status("Gürültü azaltılıyor…".into()));
                        }
                        trace!("local.prepare noise={}", config.noise_reduction);
                        let samples = noise.prepare(samples, config.noise_reduction, &abort)?;
                        if !audio::has_speech(&samples, audio::SAMPLE_RATE) {
                            return Ok(String::new());
                        }
                        if resident.model.is_none() {
                            // A configuration change during the take may have dropped the loader.
                            let loader = loading
                                .take()
                                .unwrap_or_else(|| load_model(&config, &events));
                            while !loader.is_finished() {
                                if abort.load(Ordering::SeqCst) {
                                    return Ok(String::new());
                                }
                                thread::sleep(Duration::from_millis(50));
                            }
                            resident.insert(finish_load(loader)?, Instant::now());
                        }
                        if abort.load(Ordering::SeqCst) {
                            return Ok(String::new());
                        }
                        trace!("local.transcribe");
                        transcribe(
                            resident.model.as_mut().unwrap(),
                            &config,
                            samples,
                            abort.clone(),
                        )
                    })();
                    if mode == CaptureMode::Assistant {
                        if config.asr_backend == AsrBackend::Qwen3
                            && (abort.load(Ordering::SeqCst) || result.is_err())
                        {
                            resident.clear();
                        }
                        resident.finish_use(Instant::now());
                        settle_phase(IDLE, Some(press));
                        let _ = events.send(Event::Done(String::new()));
                        if !abort.load(Ordering::SeqCst) {
                            handle_assistant_transcript(
                                result,
                                &mut assistant_card,
                                &mut next_turn_id,
                                &mut active_assistant_gen,
                                &assistant,
                                &config,
                                &events,
                            );
                        } else {
                            finish_interrupted_question(&mut assistant_card, &events);
                        }
                        continue;
                    }
                    if let Some(job) = pasting.take() {
                        let _ = job.worker.join();
                    }
                    let outcome = deliver(result, &config.paste_shortcut, &abort);
                    if config.asr_backend == AsrBackend::Qwen3
                        && (abort.load(Ordering::SeqCst) || matches!(outcome, Event::Error(_)))
                    {
                        resident.clear();
                    }
                    resident.finish_use(Instant::now());
                    // Silent takes leave loading to be reaped by the idle loop.
                    settle_phase(IDLE, Some(press));
                    let _ = events.send(outcome);
                }
            }
        }
    });
    controller
}

pub fn transcribe_file(config: &Config, audio: &std::path::Path) -> Result<String> {
    config.validate()?;
    let output = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(audio)
        .args([
            "-t", "120", "-ac", "1", "-ar", "48000", "-f", "f32le", "pipe:1",
        ])
        .output()
        .context("Ses dosyası açılamadı")?;
    if !output.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&output.stderr));
    }
    let samples = audio::decode_pcm(&output.stdout);
    let abort = Arc::new(std::sync::atomic::AtomicBool::new(false));
    if config.asr_backend == AsrBackend::Gemini {
        if !audio::has_speech(&samples, audio::CAPTURE_RATE) {
            return Ok(String::new());
        }
        return Session::start(config, abort).finish(&samples);
    }
    let samples = Processor::default().prepare(samples, config.noise_reduction, &abort)?;
    if !audio::has_speech(&samples, audio::SAMPLE_RATE) {
        return Ok(String::new());
    }
    let (events, _) = mpsc::channel();
    let mut model = finish_load(load(config, &events))?;
    transcribe(&mut model, config, samples, abort)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_capture() -> Result<Capture> {
        let mut command = std::process::Command::new("sleep");
        command.arg("30");
        let capture = Capture::from_command(command)?;
        capture.buffer.lock().unwrap().samples = vec![0.2; audio::CAPTURE_RATE / 2];
        Ok(capture)
    }

    fn fixture_config(backend: AsrBackend, tag: &str) -> (Config, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "jw-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let model_path = match backend {
            AsrBackend::Whisper => {
                let model = root.join("dummy-whisper.bin");
                std::fs::write(&model, []).unwrap();
                model
            }
            AsrBackend::Qwen3 => {
                let model = root.join("dummy-qwen");
                std::fs::create_dir_all(&model).unwrap();
                for name in [".ready", "config.json", "model.safetensors.index.json"] {
                    std::fs::write(model.join(name), []).unwrap();
                }
                model
            }
            AsrBackend::Gemini => unreachable!(),
        };
        (
            Config {
                asr_backend: backend,
                model_path,
                noise_reduction: false,
                ..Config::default()
            },
            root,
        )
    }

    fn wait_event(
        receiver: &mpsc::Receiver<Event>,
        mut accepted: impl FnMut(&Event) -> bool,
    ) -> Event {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let event = receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if accepted(&event) {
                return event;
            }
        }
    }

    #[test]
    fn queued_local_double_tap_preserves_second_release() {
        for backend in [AsrBackend::Whisper, AsrBackend::Qwen3] {
            for release_while_queued in [false, true] {
                let (config, root) = fixture_config(backend, "queued-release");
                let scratch = root.clone();
                let (events, receiver) = mpsc::channel();
                let (opened, opened_rx) = mpsc::channel();
                let (unblock, blocked) = mpsc::channel();
                let calls = std::sync::atomic::AtomicUsize::new(0);
                let (guard, probe) = mic_guard::Control::test_probe();
                let limit = Duration::from_secs(5);
                let controller = spawn_with_guard(
                    config,
                    events,
                    move || {
                        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                            opened.send(()).unwrap();
                            blocked.recv_timeout(limit).unwrap();
                        }
                        fake_capture()
                    },
                    |_, _| Loading::new(|_| anyhow::bail!("synthetic model")),
                    |_, _, _| unreachable!(),
                    |_, _| unreachable!(),
                    move |tx| {
                        Assistant::spawn_with(
                            scratch.join("no-cli"),
                            scratch.join("workspace"),
                            Arc::new(|_| unreachable!()),
                            tx,
                        )
                    },
                    Timing {
                        min_hold: Duration::from_secs(15),
                        assistant_min_hold: Duration::from_secs(15),
                        tap_max: Duration::from_secs(4),
                        double_tap_window: Duration::from_secs(4),
                        reveal_delay: Duration::from_secs(10),
                    },
                    |_| guard,
                );
                assert!(controller.start());
                opened_rx.recv_timeout(limit).unwrap();
                // Force Press2 to be queued before the engine can process Stop1.
                controller.stop();
                assert!(controller.start());
                if release_while_queued {
                    controller.stop();
                }
                unblock.send(()).unwrap();
                wait_event(&receiver, |e| matches!(e, Event::AssistantRecording { .. }));
                if !release_while_queued {
                    controller.stop();
                }
                wait_event(
                    &receiver,
                    |e| matches!(e, Event::Done(message) if message == "Kayıt çok kısa"),
                );
                assert_eq!(controller.phase.load(Ordering::SeqCst), IDLE);
                if !release_while_queued {
                    assert_eq!(probe.recv_timeout(limit).unwrap(), 2);
                    assert_eq!(probe.recv_timeout(limit).unwrap(), 0);
                }
                controller.shutdown_and_wait();
                assert!(
                    probe.try_recv().is_err(),
                    "quiet tap(s) should not mute any stream"
                );
                let _ = std::fs::remove_dir_all(root);
            }
        }
    }

    #[test]
    fn old_take_cannot_set_idle_after_newer_queued_press_has_been_released() {
        let keys = KeyState {
            last_id: 2,
            held: None,
        };
        assert!(!keys.owns_phase(1, Some(1)));
        assert!(!keys.owns_phase(1, None));
        assert!(keys.owns_phase(2, Some(2)));
        assert!(keys.owns_phase(2, None));
    }

    #[test]
    fn altgr_typing_does_not_arm_guard_but_a_held_take_does() {
        for assistant_enabled in [false, true] {
            let (mut config, root) = fixture_config(AsrBackend::Whisper, "altgr-guard");
            config.assistant_enabled = assistant_enabled;
            config.hotkey_mode = HotkeyMode::RightAlt;
            let (events, receiver) = mpsc::channel();
            let (capture_open, opened) = mpsc::channel();
            let (guard, probe) = mic_guard::Control::test_probe();
            let limit = Duration::from_secs(5);
            let controller = spawn_with_guard(
                config,
                events,
                move || {
                    let capture = fake_capture()?;
                    capture_open.send(()).unwrap();
                    Ok(capture)
                },
                |_, _| Loading::new(|_| anyhow::bail!("synthetic model")),
                |_, _, _| unreachable!(),
                |_, _| unreachable!(),
                {
                    let scratch = root.clone();
                    move |tx| {
                        Assistant::spawn_with(
                            scratch.join("no-cli"),
                            scratch.join("workspace"),
                            Arc::new(|_| unreachable!()),
                            tx,
                        )
                    }
                },
                Timing {
                    min_hold: Duration::from_secs(2),
                    assistant_min_hold: Duration::from_secs(2),
                    tap_max: Duration::from_millis(400),
                    double_tap_window: Duration::from_millis(500),
                    reveal_delay: Duration::from_millis(250),
                },
                |_| guard,
            );
            assert!(controller.start());
            opened.recv_timeout(limit).unwrap();
            controller.cancel(); // AltGr + another key
            let until = Instant::now() + limit;
            while controller.phase.load(Ordering::SeqCst) != IDLE {
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(5));
            }
            assert!(probe.try_recv().is_err());
            assert!(
                !receiver
                    .try_iter()
                    .any(|e| matches!(e, Event::MicGuard(..) | Event::Recording(_)))
            );

            assert!(controller.start());
            opened.recv_timeout(limit).unwrap();
            let event = wait_event(&receiver, |e| matches!(e, Event::MicGuard(..)));
            assert!(matches!(
                event,
                Event::MicGuard(2, mic_guard::State::Preparing)
            ));
            wait_event(&receiver, |e| matches!(e, Event::Recording(_)));
            assert_eq!(probe.recv_timeout(limit).unwrap(), 2);
            controller.stop();
            assert_eq!(probe.recv_timeout(limit).unwrap(), 0);
            controller.shutdown_and_wait();
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn mic_guard_stops_before_local_model_finishes() {
        let (mut config, root) = fixture_config(AsrBackend::Whisper, "guard-stop");
        config.assistant_enabled = false;
        let (events, receiver) = mpsc::channel();
        let (release, held) = mpsc::channel();
        let held = Arc::new(Mutex::new(Some(held)));
        let (guard, probe) = mic_guard::Control::test_probe();
        let limit = Duration::from_secs(5);
        let controller = spawn_with_guard(
            config,
            events,
            fake_capture,
            move |_, _| {
                let held = held.lock().unwrap().take().unwrap();
                Loading::new(move |_| {
                    held.recv_timeout(limit).unwrap();
                    anyhow::bail!("synthetic model failure");
                })
            },
            |_, _, _| unreachable!(),
            |_, _| unreachable!(),
            {
                let scratch = root.clone();
                move |tx| {
                    Assistant::spawn_with(
                        scratch.join("no-cli"),
                        scratch.join("workspace"),
                        Arc::new(|_| unreachable!()),
                        tx,
                    )
                }
            },
            Timing::dictation_only(Duration::ZERO),
            |_| guard,
        );
        assert!(controller.start());
        assert_eq!(probe.recv_timeout(limit).unwrap(), 1);
        wait_event(&receiver, |e| matches!(e, Event::Recording(_)));
        controller.stop();
        assert_eq!(probe.recv_timeout(limit).unwrap(), 0);
        assert_eq!(controller.phase.load(Ordering::SeqCst), PROCESSING);
        release.send(()).unwrap();
        wait_event(
            &receiver,
            |e| matches!(e, Event::Error(message) if message.contains("synthetic model failure")),
        );
        controller.shutdown_and_wait();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    #[ignore = "One minute idle plus three synthetic, real-time FFmpeg takes"]
    fn live_after_idle_reopens_ffmpeg_on_immediate_repress() {
        let (events, rx) = mpsc::channel();
        let (paste, pasted) = mpsc::channel();
        let controller = spawn_with(
            Config {
                asr_backend: AsrBackend::Gemini,
                ..Config::default()
            },
            events,
            || {
                let mut cmd = std::process::Command::new("ffmpeg");
                cmd.args([
                    "-nostdin",
                    "-loglevel",
                    "error",
                    "-re",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=420:sample_rate=48000",
                    "-f",
                    "f32le",
                    "-flush_packets",
                    "1",
                    "pipe:1",
                ]);
                Capture::from_command(cmd)
            },
            |_, _| unreachable!(),
            move |_, _, ready| {
                assert!(ready());
                paste.send(())?;
                Ok(())
            },
            |_, _| {
                let (reply, response) = mpsc::channel();
                reply.send(Ok("test".into())).unwrap();
                Session::controlled(response)
            },
        );
        let limit = Duration::from_secs(3);
        for i in 0..3 {
            if i == 1 {
                pasted.recv_timeout(limit).unwrap();
                thread::sleep(Duration::from_secs(60));
            }
            let start = Instant::now();
            assert!(controller.start());
            let buffer = loop {
                match rx.recv_timeout(limit).unwrap() {
                    Event::Recording(mic) => break mic,
                    Event::Error(e) => panic!("{e}"),
                    _ => {}
                }
            };
            while buffer.lock().unwrap().samples.len() < audio::CAPTURE_RATE / 2 {
                assert!(start.elapsed() < limit);
                thread::sleep(Duration::from_millis(5));
            }
            eprintln!(
                "take {} reached 500 ms of audio in {:?}",
                i + 1,
                start.elapsed()
            );
            assert_eq!(controller.phase.load(Ordering::SeqCst), RECORDING);
            controller.stop();
        }
        pasted.recv_timeout(limit).unwrap();
        pasted.recv_timeout(limit).unwrap();
        controller.shutdown();
    }

    #[test]
    fn failed_server_cannot_stop_a_held_microphone() {
        let (events, receiver) = mpsc::channel();
        let controller = spawn_with(
            Config {
                asr_backend: AsrBackend::Gemini,
                mute_other_apps: false,
                ..Config::default()
            },
            events,
            fake_capture,
            |_, _| unreachable!(),
            |_, _, _| panic!("no paste on error"),
            |_, _| Session::disconnected(anyhow::anyhow!("quota"), false),
        );
        for _ in 0..2 {
            assert!(controller.start());
            let Event::Recording(mic) = receiver.recv_timeout(Duration::from_secs(2)).unwrap()
            else {
                panic!()
            };
            assert!(receiver.recv_timeout(Duration::from_millis(175)).is_err());
            assert!(!mic.lock().unwrap().finished);
            assert_eq!(controller.phase.load(Ordering::SeqCst), RECORDING);
            controller.stop();
            assert!(matches!(
                receiver.recv_timeout(Duration::from_secs(2)),
                Ok(Event::Processing)
            ));
            assert!(matches!(
                receiver.recv_timeout(Duration::from_secs(2)),
                Ok(Event::Error(_))
            ));
            assert_eq!(controller.phase.load(Ordering::SeqCst), IDLE);
        }
        controller.shutdown();
    }

    #[test]
    fn second_press_opens_mic_during_slow_paste_and_defers_chord() {
        let (events, _receiver) = mpsc::channel();
        let (sessions, replies) = mpsc::channel();
        let (started, copying) = mpsc::channel();
        let (paste, pasted) = mpsc::channel();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let gate = barrier.clone();
        let controller = spawn_with(
            Config {
                asr_backend: AsrBackend::Gemini,
                ..Config::default()
            },
            events,
            fake_capture,
            |_, _| unreachable!(),
            move |text, _, ready| {
                if text == "ilk" {
                    started.send(())?;
                    gate.wait();
                }
                if ready() {
                    paste.send(text.to_owned())?;
                }
                Ok(())
            },
            move |_, _| {
                let (reply, response) = mpsc::channel();
                sessions.send(reply).unwrap();
                Session::controlled(response)
            },
        );
        let limit = Duration::from_secs(2);
        assert!(controller.start());
        controller.stop();
        replies
            .recv_timeout(limit)
            .unwrap()
            .send(Ok("ilk".into()))
            .unwrap();
        copying.recv_timeout(limit).unwrap();
        assert!(controller.start());
        let second = replies.recv_timeout(limit).unwrap();
        assert_eq!(controller.phase.load(Ordering::SeqCst), RECORDING);
        barrier.wait();
        assert!(pasted.recv_timeout(Duration::from_millis(100)).is_err());
        controller.stop();
        second.send(Ok("ikinci".into())).unwrap();
        assert_eq!(pasted.recv_timeout(limit).unwrap(), "ilk");
        assert_eq!(pasted.recv_timeout(limit).unwrap(), "ikinci");
        controller.shutdown();
    }

    #[test]
    fn canceled_paste_worker_stays_serialized_without_blocking_capture() {
        let (events, receiver) = mpsc::channel();
        let (sessions, replies) = mpsc::channel();
        let (started, copying) = mpsc::channel();
        let (paste, pasted) = mpsc::channel();
        let in_flight = Arc::new(AtomicU8::new(0));
        let concurrent = in_flight.clone();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let gate = barrier.clone();
        let controller = spawn_with(
            Config {
                asr_backend: AsrBackend::Gemini,
                ..Config::default()
            },
            events,
            fake_capture,
            |_, _| unreachable!(),
            move |text, _, ready| {
                assert_eq!(
                    concurrent.fetch_add(1, Ordering::SeqCst),
                    0,
                    "Paste workers must never overlap"
                );
                started.send(text.to_owned())?;
                if text == "ilk" {
                    gate.wait();
                }
                let result = if ready() {
                    paste.send(text.to_owned())?;
                    Ok(())
                } else {
                    Ok(())
                };
                concurrent.fetch_sub(1, Ordering::SeqCst);
                result
            },
            move |_, _| {
                let (reply, response) = mpsc::channel();
                sessions.send(reply).unwrap();
                Session::controlled(response)
            },
        );
        let limit = Duration::from_secs(2);
        assert!(controller.start());
        controller.stop();
        replies
            .recv_timeout(limit)
            .unwrap()
            .send(Ok("ilk".into()))
            .unwrap();
        assert_eq!(copying.recv_timeout(limit).unwrap(), "ilk");

        // Cancel while the first paste worker is still inside wl-copy.
        controller.cancel();
        let deadline = Instant::now() + limit;
        loop {
            match receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                Event::Done(text) if text == "Kayıt iptal edildi" => break,
                _ => {}
            }
        }
        assert_eq!(controller.phase.load(Ordering::SeqCst), IDLE);

        // Microphone capture must still start immediately while the canceled worker exits.
        assert!(controller.start());
        let second = replies.recv_timeout(limit).unwrap();
        assert_eq!(controller.phase.load(Ordering::SeqCst), RECORDING);
        controller.stop();
        second.send(Ok("ikinci".into())).unwrap();

        // The second paste worker must wait until the canceled one exits.
        assert!(copying.recv_timeout(Duration::from_millis(120)).is_err());
        barrier.wait();

        assert_eq!(copying.recv_timeout(limit).unwrap(), "ikinci");
        assert_eq!(pasted.recv_timeout(limit).unwrap(), "ikinci");
        let deadline = Instant::now() + limit;
        loop {
            match receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                Event::Done(text) if text == "ikinci" => break,
                Event::Error(error) => panic!("{error}"),
                _ => {}
            }
        }
        assert_eq!(controller.phase.load(Ordering::SeqCst), IDLE);
        controller.shutdown();
    }

    #[test]
    fn short_press_under_threshold_dismisses_immediately_and_preserves_prior_take() {
        let (events, receiver) = mpsc::channel();
        let (sessions, replies) = mpsc::channel();
        let (paste, pasted) = mpsc::channel();
        let min_hold = Duration::from_millis(120);
        let controller = spawn_with_min_hold(
            Config {
                asr_backend: AsrBackend::Gemini,
                mute_other_apps: false,
                ..Config::default()
            },
            events,
            fake_capture,
            |_, _| unreachable!(),
            move |text, _, _| {
                paste.send(text.to_owned())?;
                Ok(())
            },
            move |_, _| {
                let (reply, response) = mpsc::channel();
                sessions.send(reply).unwrap();
                Session::controlled(response)
            },
            min_hold,
        );
        let limit = Duration::from_secs(2);

        // A quick tap below the minimum hold must return straight to IDLE without Processing or paste.
        assert!(controller.start());
        let _short_reply = replies.recv_timeout(limit).unwrap();
        assert!(matches!(
            receiver.recv_timeout(limit).unwrap(),
            Event::Recording(_)
        ));
        controller.stop();
        match receiver.recv_timeout(limit).unwrap() {
            Event::Done(text) => assert_eq!(text, "Kayıt çok kısa"),
            _ => panic!("Expected immediate short-press dismissal"),
        }
        assert_eq!(controller.phase.load(Ordering::SeqCst), IDLE);
        assert!(pasted.recv_timeout(Duration::from_millis(80)).is_err());

        // A full hold (>= min_hold) proceeds normally, and a short tap while it is
        // pending does not cancel or delay the earlier take.
        assert!(controller.start());
        let first_reply = replies.recv_timeout(limit).unwrap();
        assert!(matches!(
            receiver.recv_timeout(limit).unwrap(),
            Event::Recording(_)
        ));
        thread::sleep(min_hold + Duration::from_millis(25));
        controller.stop();
        assert!(matches!(
            receiver.recv_timeout(limit).unwrap(),
            Event::Processing
        ));

        // Accidental quick tap while first take is still waiting for Gemini.
        assert!(controller.start());
        let _accidental_reply = replies.recv_timeout(limit).unwrap();
        assert!(matches!(
            receiver.recv_timeout(limit).unwrap(),
            Event::Recording(_)
        ));
        controller.stop();
        assert!(matches!(
            receiver.recv_timeout(limit).unwrap(),
            Event::Processing
        ));

        first_reply.send(Ok("gerçek kayıt".into())).unwrap();
        assert_eq!(pasted.recv_timeout(limit).unwrap(), "gerçek kayıt");
        let deadline = Instant::now() + limit;
        loop {
            match receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                Event::Done(text) if text == "gerçek kayıt" => break,
                Event::Error(error) => panic!("{error}"),
                _ => {}
            }
        }
        assert_eq!(controller.phase.load(Ordering::SeqCst), IDLE);
        controller.shutdown();
    }

    #[test]
    fn back_to_back_live_takes_preserve_order_recover_and_cancel() {
        let (events, receiver) = mpsc::channel();
        let (sessions, replies) = mpsc::channel();
        let (paste, pasted) = mpsc::channel();
        let config = Config {
            asr_backend: AsrBackend::Gemini,
            ..Config::default()
        };
        let controller = spawn_with(
            config,
            events,
            fake_capture,
            |_, _| panic!("Live takes must not load a local model"),
            move |text, _, _| {
                paste.send(text.to_owned())?;
                Ok(())
            },
            move |_, abort| {
                let (reply, response) = mpsc::channel();
                sessions.send((reply, abort)).unwrap();
                Session::controlled(response)
            },
        );
        let limit = Duration::from_secs(2);
        let next = || replies.recv_timeout(limit).unwrap();
        let complete = || {
            let deadline = Instant::now() + limit;
            loop {
                match receiver
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap()
                {
                    Event::Done(text) => break text,
                    Event::Error(error) => panic!("{error}"),
                    _ => {}
                }
            }
        };

        assert!(controller.start());
        let (first, _) = next();
        controller.stop();
        // The next press must work before the first server reply arrives.
        assert!(controller.start());
        let (second, _) = next();
        assert_eq!(controller.phase.load(Ordering::SeqCst), RECORDING);
        controller.stop();
        second.send(Ok("ikinci".into())).unwrap();
        assert!(pasted.recv_timeout(Duration::from_millis(120)).is_err());
        first.send(Ok("ilk".into())).unwrap();
        assert_eq!(pasted.recv_timeout(limit).unwrap(), "ilk");
        assert_eq!(pasted.recv_timeout(limit).unwrap(), "ikinci");
        assert_eq!(complete(), "ikinci");
        assert_eq!(controller.phase.load(Ordering::SeqCst), IDLE);

        // A failure at the front must not block the next reply or leave the
        // engine processing. Neither result can be delivered during capture.
        assert!(controller.start());
        let (failed, _) = next();
        controller.stop();
        assert!(controller.start());
        let (retry, _) = next();
        failed.send(Err(anyhow::anyhow!("zaman aşımı"))).unwrap();
        assert!(pasted.recv_timeout(Duration::from_millis(70)).is_err());
        assert_eq!(controller.phase.load(Ordering::SeqCst), RECORDING);
        controller.stop();
        retry.send(Ok("tekrar".into())).unwrap();
        assert_eq!(pasted.recv_timeout(limit).unwrap(), "tekrar");
        loop {
            if let Event::Error(text) = receiver.recv_timeout(limit).unwrap() {
                assert_eq!(text, "zaman aşımı");
                break;
            }
        }
        assert_eq!(complete(), "tekrar");
        assert_eq!(controller.phase.load(Ordering::SeqCst), IDLE);

        // A late reply after cancellation cannot overwrite the next recording.
        assert!(controller.start());
        let (old, aborted) = next();
        controller.stop();
        controller.cancel();
        assert_eq!(complete(), "Kayıt iptal edildi");
        assert!(aborted.load(Ordering::SeqCst));
        assert!(controller.start());
        let (fresh, aborted) = next();
        assert!(!aborted.load(Ordering::SeqCst));
        old.send(Ok("eski".into())).unwrap();
        controller.stop();
        fresh.send(Ok("yeni".into())).unwrap();
        assert_eq!(complete(), "yeni");
        assert_eq!(pasted.recv_timeout(limit).unwrap(), "yeni");
        assert!(pasted.try_recv().is_err());
        assert_eq!(controller.phase.load(Ordering::SeqCst), IDLE);
        controller.shutdown();
    }

    #[test]
    #[ignore = "Requires the installed Qwen model/runtime and QWEN_TEST_AUDIO pointing to jfk.wav"]
    fn qwen_reuses_model_during_recording_and_reloads_after_idle_expiry() {
        let audio = std::env::var("QWEN_TEST_AUDIO").unwrap();
        let config = Config {
            asr_backend: AsrBackend::Qwen3,
            model_path: crate::qwen::model_path(),
            language: "en".into(),
            load_on_press: true,
            model_keep_alive_secs: 1,
            noise_reduction: false,
            ..Config::default()
        };
        let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = loads.clone();
        let (events, receiver) = mpsc::channel();
        let controller = spawn_with(
            config,
            events,
            move || {
                let mut command = std::process::Command::new("ffmpeg");
                command
                    .args([
                        "-nostdin",
                        "-hide_banner",
                        "-loglevel",
                        "error",
                        "-re",
                        "-stream_loop",
                        "-1",
                        "-i",
                    ])
                    .arg(&audio)
                    .args([
                        "-ac",
                        "1",
                        "-ar",
                        "48000",
                        "-f",
                        "f32le",
                        "-flush_packets",
                        "1",
                        "pipe:1",
                    ]);
                Capture::from_command(command)
            },
            move |config, events| {
                count.fetch_add(1, Ordering::SeqCst);
                load(config, events)
            },
            |_, _, _| Ok(()),
            Session::start,
        );

        let take = || {
            controller.start();
            let buffer = loop {
                match receiver.recv_timeout(Duration::from_secs(30)).unwrap() {
                    Event::Recording(buffer) => break buffer,
                    Event::Error(error) => panic!("{error}"),
                    _ => {}
                }
            };
            let deadline = Instant::now() + Duration::from_secs(10);
            while buffer.lock().unwrap().samples.len() < 3 * audio::CAPTURE_RATE {
                assert!(Instant::now() < deadline, "Capture timed out");
                thread::sleep(Duration::from_millis(10));
            }
            controller.stop();
            loop {
                match receiver.recv_timeout(Duration::from_secs(30)).unwrap() {
                    Event::Done(text) => {
                        assert!(text.to_lowercase().contains("americ"), "{text}");
                        break;
                    }
                    Event::Backend(text) if text == "Model bellekten çıkarıldı" => {
                        panic!("Model expired during a recording")
                    }
                    Event::Error(error) => panic!("{error}"),
                    _ => {}
                }
            }
        };
        take();
        take();
        assert_eq!(
            loads.load(Ordering::SeqCst),
            1,
            "Second recording must reuse the model"
        );
        loop {
            match receiver.recv_timeout(Duration::from_secs(10)).unwrap() {
                Event::Backend(text) if text == "Model bellekten çıkarıldı" => break,
                Event::Error(error) => panic!("{error}"),
                _ => {}
            }
        }
        take();
        assert_eq!(loads.load(Ordering::SeqCst), 2, "Expired model must reload");
        controller.shutdown();
    }

    #[test]
    fn prefers_discrete_gpu_even_when_integrated_gpu_is_listed_first() {
        let selected = prefer_discrete([(false, "Intel".into()), (true, "RTX 4060".into())]);
        assert_eq!(selected, Some((1, "RTX 4060".into())));
        assert_eq!(
            prefer_discrete([(false, "Intel".into())]),
            Some((0, "Intel".into()))
        );
        assert_eq!(prefer_discrete([]), None);
    }
    fn reference_config() -> Config {
        Config {
            model_path: std::env::var("WHISPER_TEST_MODEL").unwrap().into(),
            language: "en".into(),
            ..Config::default()
        }
    }
    #[test]
    #[ignore = "Requires WHISPER_TEST_MODEL and WHISPER_TEST_AUDIO pointing to jfk.wav"]
    fn transcribes_official_reference_audio() {
        let config = reference_config();
        let audio = std::env::var("WHISPER_TEST_AUDIO").unwrap();
        let result = transcribe_file(&config, std::path::Path::new(&audio))
            .unwrap()
            .to_lowercase();
        assert!(
            result.contains("ask not what your country can do for you"),
            "{result}"
        );
        assert!(
            result.contains("ask what you can do for your country"),
            "{result}"
        );
    }

    #[test]
    #[ignore = "Requires WHISPER_TEST_MODEL and WHISPER_TEST_AUDIO pointing to jfk.wav"]
    fn transcribes_reference_speech_mixed_with_background_noise() {
        let config = reference_config();
        let audio = std::env::var("WHISPER_TEST_AUDIO").unwrap();
        let output = std::process::Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(audio)
            .args([
                "-f",
                "lavfi",
                "-i",
                "anoisesrc=color=pink:amplitude=0.1:sample_rate=48000:seed=17",
                "-filter_complex",
                "[0:a][1:a]amix=inputs=2:duration=first:normalize=0",
                "-ac",
                "1",
                "-ar",
                "48000",
                "-f",
                "f32le",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let samples = audio::decode_pcm(&output.stdout);
        let abort = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let samples = Processor::default().prepare(samples, true, &abort).unwrap();
        let (events, _) = mpsc::channel();
        let mut model = finish_load(load(&config, &events)).unwrap();
        let text = transcribe(&mut model, &config, samples, abort)
            .unwrap()
            .to_lowercase();
        // The recognizer may omit the plural ending under noise; require the
        // opening words as well as both complete phrases below.
        assert!(text.contains("and so my fellow american"), "{text}");
        assert!(
            text.contains("ask not what your country can do for you"),
            "{text}"
        );
        assert!(
            text.contains("ask what you can do for your country"),
            "{text}"
        );
    }

    #[test]
    #[ignore = "Requires WHISPER_TEST_MODEL and WHISPER_TEST_AUDIO pointing to jfk.wav"]
    fn release_before_model_loaded_preserves_first_words() {
        let audio = std::env::var("WHISPER_TEST_AUDIO").unwrap();
        let gate = Arc::new(std::sync::Barrier::new(2));
        let model_gate = gate.clone();
        let loaded = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let model_loaded = loaded.clone();
        let (events, receiver) = mpsc::channel();
        let controller = spawn_with(
            reference_config(),
            events,
            move || {
                let mut command = std::process::Command::new("ffmpeg");
                command
                    .args([
                        "-nostdin",
                        "-hide_banner",
                        "-loglevel",
                        "error",
                        "-re",
                        "-stream_loop",
                        "-1",
                        "-i",
                    ])
                    .arg(&audio)
                    .args([
                        "-ac",
                        "1",
                        "-ar",
                        "48000",
                        "-f",
                        "f32le",
                        "-flush_packets",
                        "1",
                        "pipe:1",
                    ]);
                Capture::from_command(command)
            },
            move |config, events| {
                let config = config.clone();
                let events = events.clone();
                let gate = model_gate.clone();
                let loaded = model_loaded.clone();
                Loading::new(move |_| {
                    gate.wait();
                    let model = finish_load(load(&config, &events));
                    loaded.store(true, Ordering::SeqCst);
                    model
                })
            },
            |_, _, _| Ok(()),
            Session::start,
        );
        controller.start();
        let buffer = loop {
            match receiver.recv_timeout(Duration::from_secs(5)).unwrap() {
                Event::Recording(buffer) => break buffer,
                Event::Error(e) => panic!("{e}"),
                _ => {}
            }
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while buffer.lock().unwrap().samples.len() < 11 * audio::CAPTURE_RATE {
            assert!(
                std::time::Instant::now() < deadline,
                "Audio capture timed out"
            );
            thread::sleep(Duration::from_millis(20));
        }
        controller.stop();
        loop {
            match receiver.recv_timeout(Duration::from_secs(5)).unwrap() {
                Event::Processing => break,
                Event::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
        assert!(
            !loaded.load(Ordering::SeqCst),
            "Model must still be loading at release"
        );
        assert_eq!(controller.phase.load(Ordering::SeqCst), PROCESSING);
        gate.wait();
        let result = loop {
            // An unoptimized DFN3/Whisper test build can take longer than the
            // previous Whisper-only pipeline, especially during compilation.
            match receiver.recv_timeout(Duration::from_secs(60)).unwrap() {
                Event::Done(text) => break text.to_lowercase(),
                Event::Error(e) => panic!("{e}"),
                _ => {}
            }
        };
        controller.shutdown();
        assert!(
            result.contains("and so my fellow americans"),
            "Initial audio lost: {result}"
        );
        assert!(
            result.contains("ask what you can do for your country"),
            "{result}"
        );
    }

    #[test]
    fn double_tap_triggers_assistant_followup_and_single_tap_dismisses() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "just-whisper-engine-assistant-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let mock_bin = root.join("mock-agy.sh");
        std::fs::write(
            &mock_bin,
            crate::assistant::mock_agy(
                r#"if [[ "$line" == *listele* ]]; then say "JW_ACTION Dosyaları listele"; else tool search_web kur; say "Cevap $turn"; fi"#,
                r#"
  printf '%s\n' '{"event":"step_update","step_update":{"step_type":"agent_response","text_delta":"Başlıyorum"}}'
  printf '%s\n' '{"event":"step_update","step_update":{"step_type":"tool","state":"ACTIVE","tool_name":"run_command","tool_info":{"parameters":{"CommandLine":"ls -la"}}}}'
  printf '%s\n' '{"event":"result","result":{"status":"SUCCESS","response":"Listelendi"}}'
"#,
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&mock_bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_bin, perms).unwrap();

        let (events, receiver) = mpsc::channel();
        let (sessions, replies) = mpsc::channel();
        let (paste, pasted) = mpsc::channel();
        let workspace = root.join("workspace");
        let bin = mock_bin.clone();
        let (capture_updates, captured_updates) = mpsc::channel();
        let timing = Timing {
            min_hold: Duration::from_millis(250),
            assistant_min_hold: Duration::from_millis(60),
            tap_max: Duration::from_millis(140),
            double_tap_window: Duration::from_millis(200),
            reveal_delay: Duration::from_millis(90),
        };
        let controller = spawn_with_timing(
            Config {
                asr_backend: AsrBackend::Gemini,
                assistant_enabled: true,
                ..Config::default()
            },
            events,
            fake_capture,
            |_, _| unreachable!(),
            move |text, _, _| {
                paste.send(text.to_owned())?;
                Ok(())
            },
            move |_, _| {
                let (reply, response) = mpsc::channel();
                sessions.send(reply).unwrap();
                Session::controlled(response)
            },
            move |tx| {
                capture_updates.send(tx.clone()).unwrap();
                Assistant::spawn_with(bin, workspace, Arc::new(|_| unreachable!()), tx)
            },
            timing,
        );
        let limit = Duration::from_secs(3);

        // Double-tap + hold opens assistant without pasting.
        assert!(controller.start());
        thread::sleep(Duration::from_millis(25));
        controller.stop();
        thread::sleep(Duration::from_millis(25));
        assert!(controller.start());
        let first_stt = replies.recv_timeout(limit).unwrap();
        thread::sleep(Duration::from_millis(85));
        controller.stop();
        first_stt.send(Ok("Dolar kaç TL?".into())).unwrap();

        let mut saw_activity = false;
        let deadline = Instant::now() + limit;
        let card1 = loop {
            match receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                Event::AssistantCard(card) if card.activity.contains("kur") => {
                    saw_activity = true;
                }
                Event::AssistantCard(card) if card.phase == "ready" => break card,
                _ => {}
            }
        };
        assert!(saw_activity);
        assert!(card1.visible);
        assert_eq!(card1.turns.len(), 1);
        assert_eq!(card1.turns[0].question, "Dolar kaç TL?");
        assert_eq!(card1.turns[0].answer, "Cevap 1");
        assert!(pasted.try_recv().is_err());

        // AltGr+symbol cancel during silent reveal must NOT dismiss the open card.
        assert!(controller.start());
        thread::sleep(Duration::from_millis(20));
        controller.cancel();
        thread::sleep(Duration::from_millis(260));
        while let Ok(event) = receiver.try_recv() {
            if let Event::AssistantCard(card) = event {
                assert!(card.visible, "Symbol cancel must not close assistant card");
            }
        }

        // Second double-tap + hold while card is open runs a follow-up in the same session.
        assert!(controller.start());
        thread::sleep(Duration::from_millis(25));
        controller.stop();
        thread::sleep(Duration::from_millis(25));
        assert!(controller.start());
        let second_stt = replies.recv_timeout(limit).unwrap();
        thread::sleep(Duration::from_millis(85));
        controller.stop();
        second_stt.send(Ok("Peki Euro?".into())).unwrap();

        let deadline = Instant::now() + limit;
        let card2 = loop {
            match receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                Event::AssistantCard(card) if card.phase == "ready" && card.turns.len() == 2 => {
                    break card;
                }
                _ => {}
            }
        };
        assert_eq!(card2.turns[1].question, "Peki Euro?");
        assert_eq!(card2.turns[1].answer, "Cevap 2");

        // Access updates belong to the chat, even while a follow-up is held.
        assert!(controller.start());
        controller.stop();
        assert!(controller.start());
        let updates = captured_updates.recv_timeout(limit).unwrap();
        wait_event(
            &receiver,
            |e| matches!(e, Event::AssistantCard(card) if card.phase == "listening"),
        );
        updates
            .send(AssistantUpdate::ToolAccess {
                chat_id: 0,
                approved: true,
            })
            .unwrap();
        updates
            .send(AssistantUpdate::ToolAccess {
                chat_id: 99,
                approved: false,
            })
            .unwrap();
        wait_event(
            &receiver,
            |e| matches!(e, Event::AssistantCard(card) if card.phase == "listening" && card.tools_approved),
        );
        controller.cancel();
        let card = wait_event(
            &receiver,
            |e| matches!(e, Event::AssistantCard(card) if card.phase == "ready"),
        );
        assert!(matches!(card, Event::AssistantCard(card) if card.tools_approved));
        updates
            .send(AssistantUpdate::ToolAccess {
                chat_id: 0,
                approved: false,
            })
            .unwrap();
        wait_event(
            &receiver,
            |e| matches!(e, Event::AssistantCard(card) if card.phase == "ready" && !card.tools_approved),
        );
        // Consume the canceled mock session; it must not receive a new question.
        drop(replies.recv_timeout(limit).unwrap());

        // Button responses and voice decisions resolve the same turn.
        let speak = |text: &str| {
            assert!(controller.start());
            controller.stop();
            thread::sleep(Duration::from_millis(25));
            assert!(controller.start());
            let stt = replies.recv_timeout(limit).unwrap();
            thread::sleep(Duration::from_millis(85));
            controller.stop();
            stt.send(Ok(text.into())).unwrap();
        };
        let ready = || loop {
            if let Event::AssistantCard(card) = receiver.recv_timeout(limit).unwrap()
                && card.phase == "ready"
            {
                break card;
            }
        };
        speak("Dosyaları listele");
        let proposal = ready();
        let id = proposal.approval_id.unwrap();
        assert!(!proposal.turns[2].answer.contains("Onaylıyorum"));
        controller.decide_assistant(id, false);
        let rejected = ready();
        assert!(rejected.approval_id.is_none());
        assert!(!rejected.tools_approved);
        assert_eq!(rejected.turns.len(), 3);
        assert!(rejected.turns[2].answer.contains("iptal"));

        speak("Dosyaları listele");
        let next_id = ready().approval_id.unwrap();
        assert_ne!(next_id, id);
        controller.decide_assistant(id, true); // late click
        speak("Reddet");
        let declined = ready();
        assert_eq!(declined.turns.len(), 4);
        assert!(declined.turns[3].answer.contains("iptal"));

        speak("Dosyaları listele");
        let latest = ready().approval_id.unwrap();
        controller.decide_assistant(latest, true);
        controller.decide_assistant(latest, false); // duplicate click
        let mut saw_command = false;
        loop {
            if let Event::AssistantCard(card) = receiver.recv_timeout(limit).unwrap() {
                if card.phase == "thinking" && card.activity.contains("ls -la") {
                    saw_command = true;
                }
                if card.phase == "ready" {
                    assert!(card.tools_approved && card.approval_id.is_none());
                    assert_eq!(card.turns.len(), 5);
                    assert_eq!(card.turns[4].answer, "Listelendi");
                    break;
                }
            }
        }
        assert!(saw_command);
        controller.revoke_assistant(4); // stale key from an earlier turn
        controller.revoke_assistant(5);
        let normal = ready();
        assert!(!normal.tools_approved);
        assert_eq!(normal.turns[4].answer, "Listelendi");
        assert!(normal.turns[5].answer.contains("kaldırıldı"));

        // Single quick tap dismisses the open card after the double-tap window.
        assert!(controller.start());
        thread::sleep(Duration::from_millis(25));
        controller.stop();
        let deadline = Instant::now() + limit;
        let closed = loop {
            match receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                Event::AssistantCard(card) if !card.visible => break card,
                _ => {}
            }
        };
        assert!(!closed.visible);
        assert!(closed.turns.is_empty());

        controller.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }
}
