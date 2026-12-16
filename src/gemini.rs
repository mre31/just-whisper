use crate::{audio, config::Config, noise::LiveProcessor};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    process::Command,
    sync::{Notify, mpsc, oneshot},
    time::{Instant, sleep, sleep_until, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

pub const MODEL: &str = "gemini-transcribe-live-1";
const URL: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
const KEY_ATTRIBUTES: [&str; 4] = ["application", crate::APP_ID, "service", "gemini"];
const IO_TIMEOUT: Duration = Duration::from_secs(15);
// A transport watchdog independent of the response inactivity window.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(20);
// Some turns deliver final inputTranscription segments without a separate
// completion message. Allow trailing segments before returning the result.
const FINAL_GRACE: Duration = Duration::from_millis(600);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(12);
const PACKET: usize = audio::CAPTURE_RATE / 20;

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

fn environment_key() -> Option<String> {
    ["GEMINI_API_KEY", "GOOGLE_API_KEY"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.trim().is_empty())
}

async fn api_key() -> Result<String> {
    if let Some(key) = environment_key() {
        return Ok(key.trim().to_owned());
    }
    let output = Command::new("secret-tool")
        .arg("lookup")
        .args(KEY_ATTRIBUTES)
        .kill_on_drop(true)
        .output()
        .await
        .context("Gemini için secret-tool kurun veya GEMINI_API_KEY tanımlayın")?;
    let key = String::from_utf8_lossy(&output.stdout);
    ensure!(
        output.status.success() && !key.trim().is_empty(),
        "Konuşma modeli sayfasında Gemini API anahtarını girin veya GEMINI_API_KEY tanımlayın"
    );
    Ok(key.trim().to_owned())
}

async fn store_key(key: &str) -> Result<()> {
    if key.is_empty() {
        return api_key().await.map(drop);
    }
    ensure!(
        environment_key().is_none(),
        "GEMINI_API_KEY veya GOOGLE_API_KEY zaten tanımlı. Ortam anahtarını kullanmak için alanı boş bırakın."
    );
    let mut child = Command::new("secret-tool")
        .args(["store", "--label=Just Whisper · Gemini API"])
        .args(KEY_ATTRIBUTES)
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("Anahtarı kaydetmek için secret-tool kurun veya GEMINI_API_KEY tanımlayın")?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(key.as_bytes())
        .await?;
    ensure!(
        child.wait().await?.success(),
        "Gemini API anahtarı anahtarlığa kaydedilemedi"
    );
    Ok(())
}

/// Runs on the settings worker. Neither the config nor command arguments contain the key.
pub fn configure(key: &str) -> Result<()> {
    runtime()?.block_on(async {
        timeout(Duration::from_secs(60), store_key(key.trim()))
            .await
            .context("Anahtarlık yanıt vermedi")?
    })
}

fn setup(language: &str) -> Value {
    let codes = match language {
        "tr" => vec!["tr-TR"],
        "en" => vec!["en-US"],
        _ => vec![],
    };
    json!({"setup": {
        "model": format!("models/{MODEL}"),
        "generationConfig": {"responseModalities": ["TEXT"]},
        "inputAudioTranscription": {"languageCodes": codes},
        "realtimeInputConfig": {"automaticActivityDetection": {"disabled": true}}
    }})
}

fn message(value: Value) -> Message {
    Message::Text(value.to_string().into())
}

fn audio_message(samples: &[f32]) -> Message {
    let bytes: Vec<_> = samples
        .iter()
        .flat_map(|s| ((s * 32768.0).round() as i16).to_le_bytes())
        .collect();
    message(json!({"realtimeInput": {"audio": {
        "mimeType": "audio/pcm;rate=16000", "data": STANDARD.encode(bytes)
    }}}))
}

#[derive(Debug)]
struct Interrupted;
impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Gemini bağlantısı kayıt bitmeden kesildi")
    }
}
impl std::error::Error for Interrupted {}

fn retryable(error: &anyhow::Error) -> bool {
    use tokio_tungstenite::tungstenite::Error;
    error.is::<Interrupted>() || matches!(error.downcast_ref::<Error>(),
        Some(Error::Io(_) | Error::ConnectionClosed | Error::Protocol(tokio_tungstenite::tungstenite::error::ProtocolError::ResetWithoutClosingHandshake)))
}

async fn receive<S: AsyncRead + AsyncWrite + Unpin>(ws: &mut WebSocketStream<S>) -> Result<Value> {
    loop {
        let packet = ws.next().await.context(Interrupted)??;
        match packet {
            Message::Close(frame) => {
                let code = frame.map(|f| u16::from(f.code));
                trace!("live.close code={code:?}");
                if matches!(code, None | Some(1000 | 1001 | 1006 | 1011 | 1012)) {
                    bail!(Interrupted);
                }
                bail!(
                    "Gemini bağlantıyı kapattı. API anahtarını, model erişimini ve kotayı kontrol edin."
                )
            }
            Message::Text(_) | Message::Binary(_) => {
                let value: Value = serde_json::from_slice(&packet.into_data())
                    .context("Gemini yanıtı okunamadı")?;
                if let Some(error) = value.get("error") {
                    trace!("live.api_error code={:?}", error["code"].as_u64());
                    bail!(
                        "Gemini API hatası ({}). API anahtarını ve kotayı kontrol edin.",
                        error["code"].as_u64().unwrap_or_default()
                    );
                }
                return Ok(value);
            }
            _ => continue,
        }
    }
}

type Audio = mpsc::UnboundedReceiver<Vec<f32>>;

// Each speculative update replaces the previous hypothesis. Finalized
// segments are appended and supersede the draft for that segment.
#[derive(Default)]
struct Transcript {
    committed: String,
    draft: String,
    changed: Option<Instant>,
    dirty: bool,
}

impl Transcript {
    fn text(&self) -> String {
        let prefix = self.committed.trim();
        let tail = self.draft.trim();
        if prefix.is_empty() || tail.starts_with(prefix) {
            return tail.to_owned();
        }
        if tail.is_empty() {
            return prefix.to_owned();
        }
        let space = if tail.starts_with(['.', ',', '!', '?', ':', ';']) {
            ""
        } else {
            " "
        };
        format!("{prefix}{space}{tail}")
    }

    fn update(&mut self, content: &Value, released: bool) -> Option<Duration> {
        let final_text = content["inputTranscription"]["text"]
            .as_str()
            .filter(|s| !s.trim().is_empty());
        let draft = content["interimInputTranscription"]["text"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let delay = if let Some(segment) = final_text {
            self.committed.push_str(segment);
            self.draft.clear();
            trace!("live.final released={released}");
            FINAL_GRACE
        } else if let Some(next) = draft
            && next != self.draft
        {
            self.draft = next.to_owned();
            trace!("live.interim released={released}");
            RESPONSE_TIMEOUT
        } else {
            return None;
        };
        self.changed = Some(Instant::now());
        self.dirty = true;
        Some(delay)
    }
}

#[derive(Clone, Default)]
pub struct Progress(Arc<Mutex<Transcript>>);

impl Progress {
    pub fn preview(&self) -> Option<String> {
        let mut state = self.0.lock().unwrap();
        std::mem::take(&mut state.dirty).then(|| state.text())
    }

    fn expires(&self, released: Instant) -> Instant {
        let last = self.0.lock().unwrap().changed;
        released.max(last.unwrap_or(released)) + RELEASE_TIMEOUT
    }

    pub fn expired(&self, released: std::time::Instant) -> bool {
        Instant::now() >= self.expires(released.into())
    }

    pub fn result(&self) -> Result<String> {
        let state = self.0.lock().unwrap();
        let text = state.text();
        ensure!(!text.is_empty(), "Gemini yanıt vermedi. Yeniden deneyin.");
        if !state.draft.is_empty() {
            trace!("live.draft_fallback");
        }
        Ok(text)
    }
}

async fn stream<S: AsyncRead + AsyncWrite + Unpin>(
    mut ws: WebSocketStream<S>,
    config: &Config,
    mut audio: Audio,
    abort: &AtomicBool,
    progress: &Progress,
) -> Result<String> {
    timeout(IO_TIMEOUT, async {
        ws.send(message(setup(&config.language))).await?;
        ensure!(
            receive(&mut ws).await?.get("setupComplete").is_some(),
            "Gemini oturumu başlatılamadı"
        );
        ws.send(message(json!({"realtimeInput": {"activityStart": {}}})))
            .await?;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("Gemini oturumu zaman aşımına uğradı")??;
    trace!("live.setup_complete");
    let mut processor = LiveProcessor::new(config.noise_reduction)?;
    trace!("live.filter_ready");
    let mut first = true;
    let mut frames = 0;
    let mut deadline = None;
    loop {
        tokio::select! {
            _ = async { sleep_until(deadline.unwrap()).await }, if deadline.is_some() => {
                trace!("live.deadline");
                return progress.result();
            }
            result = receive(&mut ws) => {
                let reply = match result {
                    Err(error) if deadline.is_some() && retryable(&error) => {
                        return progress.result().map_err(|_| error);
                    }
                    other => other?,
                };
                let content = &reply["serverContent"];
                let released = deadline.is_some();
                let delay = progress.0.lock().unwrap().update(content, released);
                if released && let Some(delay) = delay {
                    deadline = Some(Instant::now() + delay);
                }
                if content["turnComplete"] == true || content["generationComplete"] == true {
                    trace!("live.complete released={released}");
                    ensure!(released, Interrupted);
                    // A completed silent turn is a valid empty response.
                    return Ok(progress.result().unwrap_or_default());
                }
            }
            packet = audio.recv(), if deadline.is_none() => {
                let ended = packet.is_none();
                let samples = processor.push(packet.as_deref().unwrap_or_default(), ended, abort)?;
                if !samples.is_empty() {
                    if first { trace!("live.first_audio"); first=false; }
                    frames += samples.len();
                    timeout(IO_TIMEOUT, ws.send(audio_message(&samples))).await.context("Gemini ses aktarımı zaman aşımına uğradı")??;
                }
                if ended {
                    timeout(IO_TIMEOUT, ws.send(message(json!({"realtimeInput": {"activityEnd": {}}})))).await.context("Gemini kaydı sonlandırılamadı")??;
                    trace!("live.activity_end sent_ms={} response_timeout_ms={}",frames/16, RESPONSE_TIMEOUT.as_millis());
                    deadline = Some(Instant::now() + RESPONSE_TIMEOUT);
                }
            }
        }
    }
}

async fn run(
    config: Config,
    audio: Audio,
    abort: &AtomicBool,
    progress: &Progress,
) -> Result<String> {
    let ws = timeout(IO_TIMEOUT, async {
        trace!("live.key_lookup");
        let key = api_key().await?;
        trace!("live.connect");
        let mut request = URL.into_client_request()?;
        let mut header = tokio_tungstenite::tungstenite::http::HeaderValue::from_str(&key)
            .context("Gemini API anahtarı geçersiz")?;
        header.set_sensitive(true);
        request.headers_mut().insert("x-goog-api-key", header);
        let (ws, _) = connect_async(request)
            .await
            .context("Gemini bağlantısı kurulamadı")?;
        trace!("live.connected");
        Ok::<_, anyhow::Error>(ws)
    })
    .await
    .context("Gemini bağlantısı zaman aşımına uğradı")??;
    stream(ws, &config, audio, abort, progress).await
}

async fn cancelled(abort: &AtomicBool) {
    while !abort.load(Ordering::SeqCst) {
        sleep(Duration::from_millis(25)).await;
    }
}

// Dropping a session cancels it, even if the next take already reset the shared abort flag.
// A normal key release allows time for queued audio and the final transcript.
async fn wait_for_release(release: oneshot::Receiver<()>, progress: &Progress) -> Result<String> {
    if release.await.is_err() {
        return Ok(String::new());
    }
    let at = Instant::now();
    loop {
        sleep_until(progress.expires(at)).await;
        if Instant::now() >= progress.expires(at) {
            trace!("live.release_timeout");
            return progress.result();
        }
    }
}

/// Each take owns one connection. The capture buffer caps queued audio at MAX_SECONDS.
pub struct Session {
    pub progress: Progress,
    sender: mpsc::UnboundedSender<Vec<f32>>,
    worker: JoinHandle<Result<String>>,
    sent: usize,
    checked: usize,
    finish: oneshot::Sender<()>,
    speech: Arc<Notify>,
    recovery: Option<(Config, Arc<AtomicBool>)>,
}

impl Session {
    pub fn start(config: &Config, abort: Arc<AtomicBool>) -> Self {
        Self::start_with(config, abort, Progress::default())
    }

    fn start_with(config: &Config, abort: Arc<AtomicBool>, progress: Progress) -> Self {
        let updates = progress.clone();
        let (sender, audio) = mpsc::unbounded_channel();
        let recovery = Some((config.clone(), abort.clone()));
        let config = config.clone();
        let (finish, release) = oneshot::channel();
        let speech = Arc::new(Notify::new());
        let gate = speech.clone();
        let id = crate::diagnostics::take();
        let worker = thread::spawn(move || {
            crate::diagnostics::set_take(id);
            let runtime = runtime()?;
            let result = runtime.block_on(async {
                tokio::select! {
                    biased;
                    result = wait_for_release(release, &updates) => result,
                    _ = cancelled(&abort) => Ok(String::new()),
                    result = async {
                        gate.notified().await;
                        run(config, audio, &abort, &updates).await
                    } => result,
                }
            });
            // A DNS lookup can outlive the connection deadline.
            runtime.shutdown_background();
            if let Err(error) = &result {
                use tokio_tungstenite::tungstenite::Error;
                if let Some(Error::Http(response)) = error.downcast_ref::<Error>() {
                    trace!("live.http_error status={}", response.status().as_u16());
                } else if error.is::<tokio::time::error::Elapsed>() {
                    trace!("live.timeout");
                }
            }
            trace!(
                "live.exit ok={} transient={}",
                result.is_ok(),
                result.as_ref().is_err_and(retryable)
            );
            result
        });
        Self {
            progress,
            speech,
            recovery,
            sender,
            worker,
            sent: 0,
            checked: 0,
            finish,
        }
    }

    #[cfg(test)]
    pub fn disconnected(error: anyhow::Error, cancelled: bool) -> Self {
        let (sender, audio) = mpsc::unbounded_channel();
        drop(audio);
        let (finish, _) = oneshot::channel();
        Self {
            progress: Progress::default(),
            sender,
            finish,
            speech: Arc::default(),
            recovery: Some((Config::default(), Arc::new(AtomicBool::new(cancelled)))),
            worker: thread::spawn(move || Err(error)),
            sent: 0,
            checked: 0,
        }
    }

    #[cfg(test)]
    pub fn controlled(response: std::sync::mpsc::Receiver<Result<String>>) -> Self {
        let (sender, mut audio) = mpsc::unbounded_channel();
        let (finish, release) = oneshot::channel();
        let worker = thread::spawn(move || {
            while audio.blocking_recv().is_some() {}
            release.blocking_recv()?;
            response.recv_timeout(Duration::from_secs(5))?
        });
        Self {
            progress: Progress::default(),
            sender,
            worker,
            speech: Arc::default(),
            recovery: None,
            finish,
            sent: 0,
            checked: 0,
        }
    }

    pub fn feed(&mut self, samples: &[f32]) {
        if self.sender.is_closed() {
            return;
        }
        if self.sent == 0 && !audio::has_speech(&samples[self.checked..], audio::CAPTURE_RATE) {
            if samples.len() - self.checked >= audio::CAPTURE_RATE / 4 {
                self.checked = samples.len().saturating_sub(audio::CAPTURE_RATE / 4);
            }
            return;
        }
        if self.sent == 0 {
            trace!("live.speech audio_ms={}", samples.len() / 48);
            self.speech.notify_one();
        }
        for chunk in samples[self.sent..].chunks(PACKET) {
            if self.sender.send(chunk.to_vec()).is_err() {
                break;
            }
            self.sent += chunk.len();
        }
    }

    fn complete(mut self, samples: &[f32]) -> Result<String> {
        self.feed(samples);
        trace!(
            "live.release audio_ms={} queued_ms={}",
            samples.len() / 48,
            self.sent / 48
        );
        if self.sent == 0 && !audio::has_speech(samples, audio::CAPTURE_RATE) {
            return Ok(String::new());
        }
        let _ = self.finish.send(());
        drop(self.sender);
        join(self.worker)
    }

    pub fn finish(self, samples: &[f32]) -> Result<String> {
        let progress = self.progress.clone();
        self.finish_with(samples, move |config, abort| {
            *progress.0.lock().unwrap() = Transcript::default();
            Self::start_with(config, abort, progress)
        })
    }

    fn finish_with(
        mut self,
        samples: &[f32],
        reconnect: impl FnOnce(&Config, Arc<AtomicBool>) -> Self,
    ) -> Result<String> {
        // Only replay an interrupted live upload. Never retry quota/auth errors,
        // a cancelled take, or a request that was waiting for the final response.
        let recovery = self.recovery.take();
        let interrupted = self.sender.is_closed();
        let result = self.complete(samples);
        if interrupted
            && result.as_ref().is_err_and(retryable)
            && let Some((config, abort)) = recovery
            && !abort.load(Ordering::SeqCst)
        {
            trace!("live.retry");
            return reconnect(&config, abort).complete(samples);
        }
        result
    }
}

pub fn join(worker: JoinHandle<Result<String>>) -> Result<String> {
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("Gemini iş parçacığı durdu"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::protocol::Role;

    #[test]
    fn early_disconnect_replays_full_take_once_except_on_cancel_or_rejection() {
        let samples: Vec<_> = (0..23001).map(|i| (i as f32).sin()).collect();
        let expected = samples.clone();
        let result =
            Session::disconnected(Interrupted.into(), false).finish_with(&samples, move |_, _| {
                let (sender, mut audio) = mpsc::unbounded_channel::<Vec<f32>>();
                let (finish, release) = oneshot::channel();
                let worker = thread::spawn(move || {
                    let mut received = Vec::new();
                    while let Some(packet) = audio.blocking_recv() {
                        received.extend(packet);
                    }
                    release.blocking_recv().unwrap();
                    assert_eq!(received, expected);
                    Ok("tamam".into())
                });
                Session {
                    progress: Progress::default(),
                    sender,
                    worker,
                    finish,
                    speech: Arc::default(),
                    recovery: None,
                    checked: 0,
                    sent: 0,
                }
            });
        assert_eq!(result.unwrap(), "tamam");
        for session in [
            Session::disconnected(Interrupted.into(), true),
            Session::disconnected(anyhow::anyhow!("429"), false),
        ] {
            assert!(
                session
                    .finish_with(&samples, |_, _| panic!("must not reconnect"))
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn premature_completion_is_recoverable_and_does_not_commit_partial_text() {
        let (client, server) = tokio::io::duplex(4096);
        let client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let (_sender, audio) = mpsc::unbounded_channel();
        let config = Config {
            noise_reduction: false,
            ..Config::default()
        };
        let abort = AtomicBool::new(false);
        let progress = Progress::default();
        let mock = async {
            receive(&mut server).await.unwrap();
            server
                .send(message(json!({"setupComplete":{}})))
                .await
                .unwrap();
            receive(&mut server).await.unwrap();
            server.send(message(json!({"serverContent":{"inputTranscription":{"text":"ilk"},"turnComplete":true}}))).await.unwrap();
        };
        let (result, _) = timeout(Duration::from_secs(2), async {
            tokio::join!(stream(client, &config, audio, &abort, &progress), mock)
        })
        .await
        .unwrap();
        assert!(retryable(&result.unwrap_err()));
    }

    #[test]
    fn model_selection_and_language_hints_do_not_require_local_weights() {
        let config: Config = serde_json::from_value(json!({
            "asr_backend": MODEL, "model_path": "/missing"
        }))
        .unwrap();
        config.validate().unwrap();
        assert_eq!(serde_json::to_value(config).unwrap()["asr_backend"], MODEL);
        for (language, codes) in [
            ("tr", json!(["tr-TR"])),
            ("en", json!(["en-US"])),
            ("auto", json!([])),
        ] {
            assert_eq!(
                setup(language)["setup"]["inputAudioTranscription"]["languageCodes"],
                codes
            );
        }
    }

    #[test]
    fn incremental_capture_keeps_leading_audio_and_sends_the_tail_once() {
        let samples: Vec<_> = (0..audio::CAPTURE_RATE + 29)
            .map(|i| {
                if i < 18000 {
                    0.0
                } else {
                    (i as f32 * 0.05).sin()
                }
            })
            .collect();
        let expected = samples.clone();
        let (sender, mut audio) = mpsc::unbounded_channel::<Vec<f32>>();
        let (finish, release) = oneshot::channel();
        let worker = thread::spawn(move || {
            let mut received = Vec::new();
            while let Some(packet) = audio.blocking_recv() {
                assert!(packet.len() <= PACKET);
                received.extend(packet);
            }
            release.blocking_recv().unwrap();
            assert_eq!(received, expected);
            Ok("tamam".to_owned())
        });
        let mut session = Session {
            progress: Progress::default(),
            sender,
            worker,
            speech: Arc::default(),
            recovery: None,
            finish,
            checked: 0,
            sent: 0,
        };
        session.feed(&samples[..15000]);
        assert_eq!(session.sent, 0);
        session.feed(&samples[..21000]);
        assert_eq!(session.sent, 21000);
        session.feed(&samples[..21000]);
        session.feed(&samples[..47001]);
        assert_eq!(session.finish(&samples).unwrap(), "tamam");
    }

    #[tokio::test]
    async fn dropping_a_take_cancels_without_waiting_for_the_server() {
        let (finish, release) = oneshot::channel();
        drop(finish);
        let result = timeout(
            Duration::from_millis(100),
            wait_for_release(release, &Progress::default()),
        )
        .await;
        assert!(result.unwrap().unwrap().is_empty());
    }

    #[tokio::test]
    async fn sends_live_pcm_and_commits_only_final_segments() {
        let (client, server) = tokio::io::duplex(32000);
        let client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let (sender, audio) = mpsc::unbounded_channel();
        let config = Config {
            noise_reduction: false,
            ..Config::default()
        };
        let abort = AtomicBool::new(false);
        let progress = Progress::default();
        let mock = async {
            let request = receive(&mut server).await.unwrap();
            assert_eq!(request["setup"]["model"], "models/gemini-transcribe-live-1");
            assert_eq!(
                request["setup"]["realtimeInputConfig"]["automaticActivityDetection"]["disabled"],
                true
            );
            server
                .send(message(json!({"setupComplete": {}})))
                .await
                .unwrap();
            assert_eq!(
                receive(&mut server).await.unwrap(),
                json!({"realtimeInput": {"activityStart": {}}})
            );
            sender.send(vec![0.25; PACKET]).unwrap();
            let packet = receive(&mut server).await.unwrap();
            let audio = &packet["realtimeInput"]["audio"];
            assert_eq!(audio["mimeType"], "audio/pcm;rate=16000");
            let pcm = STANDARD.decode(audio["data"].as_str().unwrap()).unwrap();
            assert_eq!(i16::from_le_bytes([pcm[600], pcm[601]]), 8192);
            server
                .send(message(
                    json!({"serverContent":{"interimInputTranscription":{"text":"Yanlış"}}}),
                ))
                .await
                .unwrap();
            sender.send(vec![0.125; 13]).unwrap();
            drop(sender);
            let mut count = pcm.len();
            loop {
                let packet = receive(&mut server).await.unwrap();
                if packet["realtimeInput"]["activityEnd"].is_object() {
                    break;
                }
                count += STANDARD
                    .decode(packet["realtimeInput"]["audio"]["data"].as_str().unwrap())
                    .unwrap()
                    .len();
            }
            assert_eq!(count, (PACKET + 13).div_ceil(3) * 2);
            server
                .send(Message::Binary(
                    json!({"serverContent":{"inputTranscription":{"text":"İyi "}}})
                        .to_string()
                        .into_bytes()
                        .into(),
                ))
                .await
                .unwrap();
            server.send(message(json!({"serverContent":{"inputTranscription":{"text":"günler."}, "turnComplete":true}}))).await.unwrap();
        };
        let (result, _) = timeout(Duration::from_secs(5), async {
            tokio::join!(stream(client, &config, audio, &abort, &progress), mock)
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap(), "İyi günler.");
    }

    async fn missing_completion(
        drafts: &[(u64, &str)],
        segments: &[&str],
        final_delay: Duration,
    ) -> Result<String> {
        let (client, server) = tokio::io::duplex(32000);
        let client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let (sender, audio) = mpsc::unbounded_channel();
        sender.send(vec![0.25; PACKET]).unwrap();
        drop(sender);
        let config = Config {
            noise_reduction: false,
            ..Config::default()
        };
        let abort = AtomicBool::new(false);
        let progress = Progress::default();
        let mock = async {
            receive(&mut server).await.unwrap();
            server
                .send(message(json!({"setupComplete": {}})))
                .await
                .unwrap();
            loop {
                let packet = receive(&mut server).await.unwrap();
                if packet["realtimeInput"]["activityEnd"].is_object() {
                    break;
                }
            }
            for (seconds, text) in drafts {
                sleep(Duration::from_secs(*seconds)).await;
                server
                    .send(message(
                        json!({"serverContent":{"interimInputTranscription":{"text":text}}}),
                    ))
                    .await
                    .unwrap();
            }
            sleep(final_delay).await;
            for text in segments {
                server
                    .send(message(
                        json!({"serverContent":{"inputTranscription":{"text":text}}}),
                    ))
                    .await
                    .unwrap();
                sleep(Duration::from_millis(50)).await;
            }
        };
        let (finish, release) = oneshot::channel();
        finish.send(()).unwrap();
        let released = Instant::now();
        let client = async {
            tokio::select! {
                result = wait_for_release(release, &progress) => result,
                result = stream(client, &config, audio, &abort, &progress) => result,
            }
        };
        let (result, _) = timeout(Duration::from_secs(40), async {
            tokio::join!(client, mock)
        })
        .await
        .unwrap();
        assert!(!progress.expired(released.into_std()));
        result
    }

    #[tokio::test]
    async fn final_segments_do_not_require_an_extra_completion_packet() {
        assert_eq!(
            missing_completion(&[(0, "taslak")], &["İlk ", "kayıt."], Duration::ZERO)
                .await
                .unwrap(),
            "İlk kayıt."
        );
    }

    #[tokio::test]
    async fn accepts_a_final_transcript_after_the_previous_six_second_limit() {
        let result =
            missing_completion(&[(0, "taslak")], &["Kesin yanıt."], Duration::from_secs(9)).await;
        assert_eq!(result.unwrap(), "Kesin yanıt.");
    }

    #[tokio::test]
    async fn missing_final_response_uses_the_latest_draft() {
        assert_eq!(
            missing_completion(&[(0, "eskisi"), (1, "son taslak")], &[], Duration::ZERO)
                .await
                .unwrap(),
            "son taslak"
        );
    }

    #[tokio::test]
    async fn changing_drafts_keep_both_deadlines_alive_and_final_wins() {
        let result = missing_completion(
            &[(0, "bugün"), (8, "bugün hava"), (8, "bugün hava iyi")],
            &["Bugün hava güzel."],
            Duration::from_secs(6),
        )
        .await;
        assert_eq!(result.unwrap(), "Bugün hava güzel.");
    }

    #[tokio::test]
    async fn empty_updates_cannot_produce_a_paste() {
        let result = missing_completion(&[(0, "  ")], &[], Duration::ZERO).await;
        assert!(result.is_err());
    }

    #[test]
    fn revisions_replace_the_draft_and_duplicates_do_not_reset_the_clock() {
        let progress = Progress::default();
        let draft = |s: &str| {
            progress
                .0
                .lock()
                .unwrap()
                .update(&json!({"interimInputTranscription":{"text":s}}), true)
        };
        assert_eq!(draft("güm"), Some(RESPONSE_TIMEOUT));
        assert_eq!(progress.preview().unwrap(), "güm");
        assert_eq!(draft(" güm  "), None);
        assert_eq!(draft(" "), None);
        assert!(progress.preview().is_none());
        assert_eq!(draft("gün"), Some(RESPONSE_TIMEOUT));
        assert_eq!(progress.preview().unwrap(), "gün");
        progress
            .0
            .lock()
            .unwrap()
            .update(&json!({"inputTranscription":{"text":"Gün bitti."}}), true);
        assert_eq!(progress.result().unwrap(), "Gün bitti.");
        draft("İyi geceler");
        assert_eq!(progress.result().unwrap(), "Gün bitti. İyi geceler");
    }

    #[tokio::test]
    async fn errors_do_not_echo_credentials_or_return_partial_text() {
        let (client, server) = tokio::io::duplex(4096);
        let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        server
            .send(message(
                json!({"error":{"code":403,"message":"some-secret"}}),
            ))
            .await
            .unwrap();
        let error = receive(&mut client).await.unwrap_err().to_string();
        assert!(error.contains("403"));
        assert!(!error.contains("some-secret"));
    }
}
