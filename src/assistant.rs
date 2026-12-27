mod activity;
mod consent;
pub mod screen;

use crate::config;
use activity::format_tool_activity;
use anyhow::{Context, Result, bail};
use base64::Engine as _;
use consent::Consent;
use screen::Shot;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    io::{BufRead, BufReader, Read, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Sender},
    },
    thread,
};

pub const AGENT_NAME: &str = "just-whisper-assistant";
const MAX_SOURCES: usize = 5;
const MAX_STDERR_BYTES: usize = 8192;

const SEARCH_PROMPT: &str = include_str!("assistant/search.md");
const ACTION_PROMPT: &str = include_str!("assistant/action.md");
const ACTION_MODEL: &str = "gemini-pro-orchestrator-neon";
const ACTION_PREFIX: &str = "JW_ACTION ";
const REVOKE: &str = "JW_REVOKE";
const SOURCES: &str = "JW_SOURCES";
const SEARCH_SETTINGS: &str = r#"{"toolPermission":"always-proceed","permissions":{"deny":["command(*)","write_file(*)","read_file(*)","mcp(*)"]}}"#;
const ACTION_SETTINGS: &str = r#"{"toolPermission":"always-proceed"}"#;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Source {
    pub label: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Turn {
    pub id: u64,
    pub question: String,
    pub answer: String,
    pub sources: Vec<Source>,
    /// The question refers to the screen. The app attaches a screenshot.
    pub screen: bool,
    /// Images the answer shows, in `![caption](url)` lines.
    pub images: Vec<crate::images::CardImage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssistantUpdate {
    ToolAccess {
        chat_id: u64,
        approved: bool,
    },
    Activity {
        generation: u64,
        text: String,
    },
    Delta {
        generation: u64,
        text: String,
    },
    Done {
        generation: u64,
        approval_required: bool,
        answer: String,
        sources: Vec<Source>,
    },
    Error {
        generation: u64,
        message: String,
    },
}

enum WorkerCommand {
    Prewarm {
        model: String,
        effort: String,
    },
    Ask {
        chat_id: u64,
        generation: u64,
        question: String,
        screen: Option<u64>,
        model: String,
        effort: String,
    },
    Reset,
    Shutdown,
}

// Keep both process handles reachable from the engine while the worker is
// blocked on stdout. Each process leads its own group, including its shell.
#[derive(Default)]
struct ChildSlot(Mutex<Option<Child>>);

impl ChildSlot {
    fn stop(&self) {
        if let Some(mut child) = self.0.lock().unwrap().take() {
            // SAFETY: process_group(0) creates a private group with this child's
            // PID. The child has not been reaped, so the PID cannot be reused.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
        }
    }

    fn alive(&self) -> bool {
        let mut guard = self.0.lock().unwrap();
        if let Some(child) = guard.as_mut() {
            match child.try_wait() {
                Ok(None) => return true,
                Ok(Some(_)) => *guard = None,
                Err(_) => {}
            }
        }
        false
    }
}

#[derive(Default)]
struct Children {
    search: ChildSlot,
    reading_search: AtomicBool,
    action: ChildSlot,
}

impl Children {
    fn stop(&self) {
        self.action.stop();
        self.search.stop();
    }
}

/// Takes a screenshot for the turn with the given ID.
pub type Capture = Arc<dyn Fn(u64) -> Result<Shot> + Send + Sync>;

#[derive(Clone)]
pub struct Assistant {
    sender: Sender<WorkerCommand>,
    generation: Arc<AtomicU64>,
    chat_id: Arc<AtomicU64>,
    children: Arc<Children>,
}

impl Assistant {
    pub fn is_pending_decision(text: &str) -> bool {
        matches!(
            consent::parse(text, true),
            Consent::ApprovePending | Consent::Decline | Consent::Revoke
        )
    }

    pub fn spawn(updates: Sender<AssistantUpdate>) -> Self {
        Self::spawn_with(
            resolve_agy_binary(),
            workspace_dir(),
            Arc::new(screen::capture),
            updates,
        )
    }

    pub fn spawn_with(
        binary: PathBuf,
        workspace: PathBuf,
        capture: Capture,
        updates: Sender<AssistantUpdate>,
    ) -> Self {
        let (sender, receiver) = mpsc::channel();
        let generation = Arc::new(AtomicU64::new(0));
        let children = Arc::new(Children::default());
        let worker_gen = generation.clone();
        let worker_child = children.clone();

        thread::spawn(move || {
            run_worker(
                binary,
                workspace,
                capture,
                receiver,
                updates,
                worker_gen,
                worker_child,
            );
        });

        Self {
            sender,
            generation,
            chat_id: Arc::new(AtomicU64::new(0)),
            children,
        }
    }

    pub fn prewarm(&self, model: &str, effort: &str) {
        let _ = self.sender.send(WorkerCommand::Prewarm {
            model: model.trim().to_owned(),
            effort: effort.trim().to_owned(),
        });
    }

    /// `screen` names the card turn that receives the screenshot when the
    /// question refers to the user's screen.
    pub fn ask(&self, question: String, screen: Option<u64>, model: &str, effort: &str) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        // Cancel an active operator without losing the parked Hydrogen chat.
        self.children.action.stop();
        if self.children.reading_search.load(Ordering::SeqCst) {
            self.children.search.stop();
        }
        let _ = self.sender.send(WorkerCommand::Ask {
            chat_id: self.chat_id(),
            generation,
            question,
            screen,
            model: model.trim().to_owned(),
            effort: effort.trim().to_owned(),
        });
        generation
    }

    pub fn chat_id(&self) -> u64 {
        self.chat_id.load(Ordering::SeqCst)
    }

    pub fn reset(&self) {
        self.chat_id.fetch_add(1, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.children.stop();
        let _ = self.sender.send(WorkerCommand::Reset);
    }

    pub fn shutdown(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.children.stop();
        let _ = self.sender.send(WorkerCommand::Shutdown);
    }
}

pub fn workspace_dir() -> PathBuf {
    config::data_dir().join("assistant")
}

pub fn resolve_agy_binary() -> PathBuf {
    if let Some(custom) = std::env::var_os("WHISPER_AGY_BIN").filter(|v| !v.is_empty()) {
        return PathBuf::from(custom);
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let local = PathBuf::from(home).join(".local/bin/agy");
        if local.is_file() {
            return local;
        }
    }
    PathBuf::from("agy")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Search,
    Action,
}

fn ensure_agent_workspace(workspace: &Path) -> Result<()> {
    let agents_dir = workspace.join(".agents/agents");
    std::fs::create_dir_all(&agents_dir).context("Asistan çalışma dizini oluşturulamadı")?;
    let agent_path = agents_dir.join(format!("{AGENT_NAME}.md"));
    if std::fs::read_to_string(&agent_path).as_deref().ok() != Some(SEARCH_PROMPT) {
        std::fs::write(&agent_path, SEARCH_PROMPT).context("Asistan ajan tanımı yazılamadı")?;
    }
    Ok(())
}

struct Pipes {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr: Arc<Mutex<String>>,
}

impl Pipes {
    fn stderr(&self) -> String {
        self.stderr
            .lock()
            .map(|text| text.trim().to_owned())
            .unwrap_or_default()
    }

    fn read_line(&mut self, line: &mut String) -> Result<()> {
        line.clear();
        let read = self
            .stdout
            .read_line(line)
            .context("Asistan yanıtı okunamadı")?;
        if read == 0 {
            let detail = self.stderr();
            if !detail.is_empty() {
                bail!("{detail}");
            }
            bail!("Antigravity oturumu sonuç alınamadan kapandı");
        }
        Ok(())
    }
}

fn spawn_process(
    binary: &Path,
    workspace: &Path,
    model: &str,
    slot: &ChildSlot,
    role: Role,
) -> Result<Pipes> {
    ensure_agent_workspace(workspace)?;
    trace!("assistant.spawn model={model}");

    let mut command = Command::new(binary);
    crate::process::stop_with_parent(&mut command);
    command
        .process_group(0)
        .current_dir(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    match role {
        // ACP is the only AGY interface that accepts image prompts. The chat
        // agent keeps its single web search tool and never reads files.
        Role::Search => command.args(["--agent", AGENT_NAME, "--settings", SEARCH_SETTINGS, "acp"]),
        // Use the stock AGY agent with its complete tool set. No custom
        // tool list, inherited search restrictions or search model effort.
        Role::Action => command
            .args([
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--disable-slash-commands",
                "--settings",
                ACTION_SETTINGS,
                "--model",
            ])
            .arg(model),
    };

    let mut child = command.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            anyhow::anyhow!(
                "Antigravity CLI (agy) bulunamadı. Kurulumdan sonra 'agy login' ile oturum açın."
            )
        } else {
            anyhow::anyhow!("Antigravity CLI başlatılamadı: {error}")
        }
    })?;

    let stdin = child
        .stdin
        .take()
        .context("Antigravity CLI giriş akışı açılamadı")?;
    let stdout = child
        .stdout
        .take()
        .context("Antigravity CLI çıkış akışı açılamadı")?;
    let stderr_pipe = child.stderr.take();
    let stderr = Arc::new(Mutex::new(String::new()));
    if let Some(mut pipe) = stderr_pipe {
        let capture = stderr.clone();
        thread::spawn(move || {
            let mut buffer = [0u8; 1024];
            let mut total = 0usize;
            while let Ok(read) = pipe.read(&mut buffer) {
                if read == 0 {
                    break;
                }
                if total < MAX_STDERR_BYTES {
                    let take = read.min(MAX_STDERR_BYTES - total);
                    let chunk = String::from_utf8_lossy(&buffer[..take]);
                    if let Ok(mut guard) = capture.lock() {
                        guard.push_str(&chunk);
                    }
                    total += take;
                }
            }
        });
    }

    *slot.0.lock().unwrap() = Some(child);

    Ok(Pipes {
        stdin,
        stdout: BufReader::new(stdout),
        stderr,
    })
}

/// The Hydrogen chat over the Agent Client Protocol (JSON-RPC on stdio).
struct AcpSession {
    model: String,
    effort: String,
    pipes: Pipes,
    session: String,
    next_id: u64,
}

impl AcpSession {
    fn start(
        binary: &Path,
        workspace: &Path,
        model: &str,
        effort: &str,
        slot: &ChildSlot,
    ) -> Result<Self> {
        let pipes = spawn_process(binary, workspace, model, slot, Role::Search)?;
        let mut acp = Self {
            model: model.to_owned(),
            effort: effort.to_owned(),
            pipes,
            session: String::new(),
            next_id: 0,
        };
        acp.call(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "terminal": false,
                },
            }),
        )?;
        let created = acp.call("session/new", json!({"cwd": workspace, "mcpServers": []}))?;
        acp.session = created
            .get("sessionId")
            .and_then(Value::as_str)
            .context("Antigravity oturumu açılamadı")?
            .to_owned();
        for (option, value) in [("model", model), ("thought_level", effort)] {
            if !value.is_empty() {
                let session = acp.session.clone();
                acp.call(
                    "session/set_config_option",
                    json!({"sessionId": session, "configId": option, "value": value}),
                )?;
            }
        }
        Ok(acp)
    }

    fn send(&mut self, method: &str, params: Value) -> Result<u64> {
        self.next_id += 1;
        // Keep the ID first. Fixed key order makes the stream easy to audit.
        writeln!(
            self.pipes.stdin,
            r#"{{"jsonrpc":"2.0","id":{},"method":"{method}","params":{params}}}"#,
            self.next_id
        )?;
        self.pipes.stdin.flush()?;
        Ok(self.next_id)
    }

    /// Reads until the response to `id`, passing session updates on.
    fn wait(
        &mut self,
        id: u64,
        mut on_update: impl FnMut(StreamItem) -> Result<()>,
    ) -> Result<Value> {
        let mut line = String::new();
        loop {
            self.pipes.read_line(&mut line)?;
            let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if let Some(method) = message.get("method").and_then(Value::as_str) {
                if let Some(request) = message.get("id") {
                    self.refuse(request, method, message.get("params"))?;
                } else if method == "session/update"
                    && let Some(item) = message
                        .get("params")
                        .and_then(|params| params.get("update"))
                        .and_then(parse_acp_update)
                {
                    on_update(item)?;
                }
                continue;
            }
            if message.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                let detail = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Asistan yanıt veremedi");
                bail!("{detail}");
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.send(method, params)?;
        self.wait(id, |_| Ok(()))
    }

    /// The chat never grants tools beyond its agent definition, and it
    /// offers the agent no client file system or terminal.
    fn refuse(&mut self, id: &Value, method: &str, params: Option<&Value>) -> Result<()> {
        let reject = params
            .and_then(|params| params.get("options"))
            .and_then(Value::as_array)
            .and_then(|options| {
                options.iter().find(|option| {
                    option
                        .get("kind")
                        .and_then(Value::as_str)
                        .is_some_and(|kind| kind.starts_with("reject"))
                })
            })
            .and_then(|option| option.get("optionId"));
        let reply = match (method, reject) {
            ("session/request_permission", Some(option)) => json!({
                "jsonrpc": "2.0", "id": id,
                "result": {"outcome": {"outcome": "selected", "optionId": option}},
            }),
            ("session/request_permission", None) => json!({
                "jsonrpc": "2.0", "id": id,
                "result": {"outcome": {"outcome": "cancelled"}},
            }),
            _ => json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": "Method not found"},
            }),
        };
        trace!("assistant.refused method={method}");
        writeln!(self.pipes.stdin, "{reply}")?;
        self.pipes.stdin.flush()?;
        Ok(())
    }

    fn prompt(&mut self, text: &str, shot: Option<&Shot>, turn: &Request) -> Result<u64> {
        let mut blocks = Vec::new();
        if let Some(shot) = shot {
            blocks.push(json!({
                "type": "image",
                "mimeType": shot.mime,
                "data": base64::engine::general_purpose::STANDARD.encode(&shot.data),
            }));
        }
        blocks.push(json!({"type": "text", "text": text}));
        let session = self.session.clone();
        // A reset may have happened during process startup.
        turn.check_current()?;
        self.send(
            "session/prompt",
            json!({"sessionId": session, "prompt": blocks}),
        )
    }

    fn reply(&mut self, id: u64, turn: &Request) -> Result<Reply> {
        let mut builder = ReplyBuilder::new(turn, Role::Search);
        let result = self.wait(id, |item| {
            turn.check_current()?;
            builder.push(item).map(drop)
        })?;
        turn.check_current()?;
        let reason = result
            .get("stopReason")
            .and_then(Value::as_str)
            .unwrap_or("end_turn");
        trace!("assistant.turn_done stop={reason}");
        // A long answer cut at the token limit is still worth showing.
        let status = match reason {
            "end_turn" | "max_tokens" | "max_turn_requests" => "SUCCESS".to_owned(),
            other => other.to_uppercase(),
        };
        builder
            .push(StreamItem::Result {
                status,
                response: String::new(),
                error: String::new(),
            })?
            .context("Asistan yanıt veremedi")
    }
}

struct Reply {
    answer: String,
    sources: Vec<Source>,
}

impl Reply {
    fn message(text: impl Into<String>) -> Self {
        Self {
            answer: text.into(),
            sources: Vec::new(),
        }
    }
}

struct Request<'a> {
    chat_id: u64,
    generation: u64,
    counter: &'a AtomicU64,
    updates: &'a Sender<AssistantUpdate>,
}

impl Request<'_> {
    fn check_current(&self) -> Result<()> {
        if self.generation != self.counter.load(Ordering::SeqCst) {
            bail!("İstek iptal edildi");
        }
        Ok(())
    }

    fn activity(&self, text: String) {
        let _ = self.updates.send(AssistantUpdate::Activity {
            generation: self.generation,
            text,
        });
    }
}

#[derive(Serialize)]
struct Task {
    user_request: String,
    context: String,
}

struct Chat {
    binary: PathBuf,
    workspace: PathBuf,
    capture: Capture,
    children: Arc<Children>,
    search: Option<AcpSession>,
    approved: bool,
    pending: Option<Task>,
    previous_result: Option<String>,
    recent: VecDeque<(String, String)>,
    reconnect: bool,
}

impl Chat {
    fn search_session(&mut self, model: &str, effort: &str) -> Result<&mut AcpSession> {
        if !self.search.as_ref().is_some_and(|live| {
            live.model == model && live.effort == effort && self.children.search.alive()
        }) {
            self.children.search.stop();
            self.search = None;
            self.reconnect = !self.recent.is_empty();
            self.search = Some(AcpSession::start(
                &self.binary,
                &self.workspace,
                model,
                effort,
                &self.children.search,
            )?);
        }
        Ok(self.search.as_mut().unwrap())
    }

    fn ask(
        &mut self,
        turn: &Request,
        mut question: String,
        screen: Option<u64>,
        model: &str,
        effort: &str,
    ) -> Result<Reply> {
        // Approval is chat-local. A pending task can only be accepted by the
        // very next user utterance, never by an answer from either model.
        let pending = self.pending.take();
        let consent = consent::parse(&question, pending.is_some());
        match consent {
            Consent::GrantChat => {
                self.set_approval(turn, true);
                return Ok(Reply::message(
                    "Bu sohbet için tüm AGY araçlarına erişim açık.",
                ));
            }
            Consent::Revoke => {
                let confirmation = self.revoke(turn);
                let followup = consent::withdrawal(&question).unwrap_or_default();
                if followup.is_empty() {
                    return Ok(confirmation);
                }
                question = followup.to_owned();
            }
            Consent::Decline if pending.is_some() => {
                return Ok(Reply::message("İşlem iptal edildi."));
            }
            Consent::ApprovePending => {
                self.set_approval(turn, true);
                return self.execute(turn, pending.context("Onay bekleyen işlem yok")?);
            }
            _ => {}
        }

        // Capture before the model starts, while the screen still shows
        // what the user referred to. The Shell hides the card for it.
        let shot = match screen {
            Some(card_turn) => {
                turn.check_current()?;
                turn.activity("Ekrana bakıyorum…".into());
                trace!("assistant.capture");
                Some((self.capture)(card_turn)?)
            }
            None => None,
        };

        self.children.reading_search.store(true, Ordering::SeqCst);
        turn.check_current()?;
        self.search_session(model, effort)?;
        let input = self.search_input(&question);
        let live = self.search.as_mut().unwrap();
        let id = match live.prompt(&input, shot.as_ref(), turn) {
            Ok(id) => id,
            Err(error) => {
                // Only retry search. Replaying an operator request could repeat a change.
                turn.check_current()?;
                let detail = live.pipes.stderr();
                if !detail.is_empty() {
                    bail!("{detail}");
                }
                self.children.search.stop();
                self.search = None;
                self.search_session(model, effort)?;
                let input = self.search_input(&question);
                self.search
                    .as_mut()
                    .unwrap()
                    .prompt(&input, shot.as_ref(), turn)
                    .with_context(|| format!("Asistana soru gönderilemedi: {error}"))?
            }
        };
        let reply = self.search.as_mut().unwrap().reply(id, turn)?;
        self.children.reading_search.store(false, Ordering::SeqCst);
        self.reconnect = false;
        self.previous_result = None;
        if reply.answer == REVOKE {
            return Ok(self.revoke(turn));
        }
        let Some(context) = reply.answer.strip_prefix(ACTION_PREFIX) else {
            return Ok(reply);
        };
        if context.trim().is_empty() || context.contains(['\r', '\n']) {
            bail!("İşlem netleşmedi. Lütfen isteğinizi yeniden belirtin.");
        }
        let task = Task {
            user_request: question,
            context: context.trim().to_owned(),
        };
        if consent == Consent::Grant {
            self.set_approval(turn, true);
        }
        if self.approved {
            return self.execute(turn, task);
        }
        let prompt = format!("**Önerilen işlem**\n{}", task.context);
        self.pending = Some(task);
        Ok(Reply::message(prompt))
    }

    fn search_input(&self, question: &str) -> String {
        if self.reconnect {
            json!({"recent_history": self.recent, "previous_local_result": self.previous_result, "user_request": question}).to_string()
        } else if let Some(result) = &self.previous_result {
            json!({"previous_local_result": result, "user_request": question}).to_string()
        } else {
            question.to_owned()
        }
    }

    fn revoke(&mut self, turn: &Request) -> Reply {
        self.set_approval(turn, false);
        self.pending = None;
        Reply::message("İşlem izni kaldırıldı. Normal sohbete döndük.")
    }

    fn set_approval(&mut self, turn: &Request, approved: bool) {
        self.approved = approved;
        let _ = turn.updates.send(AssistantUpdate::ToolAccess {
            chat_id: turn.chat_id,
            approved,
        });
    }

    fn execute(&mut self, turn: &Request, task: Task) -> Result<Reply> {
        turn.check_current()?;
        anyhow::ensure!(self.approved, "Araç kullanımı için onay gerekli");
        turn.activity("İşlemi hazırlıyorum…".into());
        // If interrupted, the next turn must not assume the task succeeded.
        self.previous_result = Some("İşlem tamamlanmadan durdu. Sonuç doğrulanmadı.".into());
        let mut live = spawn_process(
            &self.binary,
            &self.workspace,
            ACTION_MODEL,
            &self.children.action,
            Role::Action,
        )?;
        let input = format!("{ACTION_PROMPT}\n{}", serde_json::to_string(&task)?);
        let result = send_input(&mut live, &input, turn)
            .and_then(|_| read_reply(&mut live, turn, Role::Action));
        self.children.action.stop();
        let reply = result?;
        if reply.answer == REVOKE {
            self.previous_result = None;
            return Ok(self.revoke(turn));
        }
        // The search agent stays alive. Give it the outcome when it next
        // needs to resolve a follow-up, without an extra model round trip.
        self.previous_result = Some(reply.answer.chars().take(4096).collect());
        Ok(reply)
    }
}

fn run_worker(
    binary: PathBuf,
    workspace: PathBuf,
    capture: Capture,
    receiver: mpsc::Receiver<WorkerCommand>,
    updates: Sender<AssistantUpdate>,
    generation_counter: Arc<AtomicU64>,
    children: Arc<Children>,
) {
    let mut chat = Chat {
        binary,
        workspace,
        capture,
        children,
        search: None,
        approved: false,
        pending: None,
        previous_result: None,
        recent: VecDeque::new(),
        reconnect: false,
    };
    while let Ok(command) = receiver.recv() {
        match command {
            WorkerCommand::Shutdown => break,
            WorkerCommand::Reset => {
                trace!("assistant.reset");
                chat.children.stop();
                chat.search = None;
                chat.approved = false;
                chat.pending = None;
                chat.previous_result = None;
                chat.recent.clear();
                chat.reconnect = false;
            }
            WorkerCommand::Prewarm { model, effort } => {
                let _ = chat.search_session(&model, &effort);
            }
            WorkerCommand::Ask {
                chat_id,
                generation,
                question,
                screen,
                model,
                effort,
            } => {
                let turn = Request {
                    chat_id,
                    generation,
                    counter: &generation_counter,
                    updates: &updates,
                };
                let prompt: String = question.chars().take(2048).collect();
                let result = turn
                    .check_current()
                    .and_then(|()| chat.ask(&turn, question, screen, &model, &effort));
                if chat.children.reading_search.swap(false, Ordering::SeqCst) {
                    // A failed or interrupted search cannot safely reuse its stream.
                    chat.children.search.stop();
                    chat.search = None;
                }
                if turn.check_current().is_err() {
                    chat.pending = None;
                    continue;
                }
                if let Ok(reply) = &result {
                    // Recovery only. Normal turns retain the original AGY conversation.
                    if chat.recent.len() == 6 {
                        chat.recent.pop_front();
                    }
                    chat.recent
                        .push_back((prompt, reply.answer.chars().take(4096).collect()));
                }
                let update = match result {
                    Ok(Reply { answer, sources }) => AssistantUpdate::Done {
                        generation,
                        approval_required: chat.pending.is_some(),
                        answer,
                        sources,
                    },
                    Err(error) => {
                        trace!("assistant.turn_failed");
                        chat.children.action.stop();
                        AssistantUpdate::Error {
                            generation,
                            message: format_error(&format!("{error:#}")),
                        }
                    }
                };
                let _ = updates.send(update);
            }
        }
    }
    chat.children.stop();
}

fn send_input(live: &mut Pipes, question: &str, turn: &Request) -> Result<()> {
    let payload = json!({"event": "user", "message": {"content": question}});
    // A reset may have happened during process startup.
    turn.check_current()?;
    writeln!(live.stdin, "{payload}")?;
    live.stdin.flush()?;
    Ok(())
}

/// Splits the app-only source line from the answer. While streaming, a
/// partial marker at the start of the last line is hidden too.
fn split_sources(text: &str) -> (&str, &str) {
    if let Some(index) = text.find(SOURCES) {
        return (&text[..index], &text[index + SOURCES.len()..]);
    }
    let start = text.rfind('\n').map_or(0, |index| index + 1);
    let last = text[start..].trim_start();
    if !last.is_empty() && SOURCES.starts_with(last) {
        return (&text[..start], "");
    }
    (text, "")
}

/// Turns AGY events of either interface into the card's live updates and the
/// final reply. Hides routing markers and operator progress reports.
struct ReplyBuilder<'a, 'b> {
    turn: &'a Request<'b>,
    role: Role,
    streamed: String,
    progress: activity::Progress,
    used_tool: bool,
    sources: Vec<Source>,
    seen_urls: HashSet<String>,
    shown: usize,
}

impl<'a, 'b> ReplyBuilder<'a, 'b> {
    fn new(turn: &'a Request<'b>, role: Role) -> Self {
        Self {
            turn,
            role,
            streamed: String::new(),
            progress: activity::Progress::default(),
            used_tool: false,
            sources: Vec::new(),
            seen_urls: HashSet::new(),
            shown: 0,
        }
    }

    fn push(&mut self, item: StreamItem) -> Result<Option<Reply>> {
        match item {
            StreamItem::Activity(text) => {
                self.used_tool = true;
                trace!("assistant.activity");
                self.progress.flush(&mut self.streamed);
                self.turn.activity(self.progress.for_tool(text));
            }
            StreamItem::ToolSources(found) => {
                self.used_tool = true;
                if self.role == Role::Search {
                    merge_sources(&mut self.sources, &mut self.seen_urls, found);
                }
            }
            StreamItem::TextDelta(delta) => {
                if self.role == Role::Action {
                    self.progress.push(&delta, &mut self.streamed);
                } else {
                    self.streamed.push_str(&delta);
                }
                let visible = match self.role {
                    Role::Search => split_sources(&self.streamed).0,
                    Role::Action => &self.streamed,
                };
                let start = visible.trim_start();
                if visible.len() != self.shown
                    && !REVOKE.starts_with(start)
                    && !start.starts_with(REVOKE)
                    && !(self.role == Role::Search
                        && (ACTION_PREFIX.starts_with(start) || start.starts_with(ACTION_PREFIX)))
                {
                    self.shown = visible.len();
                    let _ = self.turn.updates.send(AssistantUpdate::Delta {
                        generation: self.turn.generation,
                        text: visible.to_owned(),
                    });
                }
            }
            StreamItem::Result {
                status,
                response,
                error,
            } => {
                trace!("assistant.turn_done status={status}");
                if status != "SUCCESS" {
                    if !error.trim().is_empty() {
                        bail!("{error}");
                    }
                    bail!("Asistan yanıt veremedi ({status})");
                }
                self.progress.flush(&mut self.streamed);
                let response = if self.role == Role::Action {
                    activity::answer_only(&response)
                } else {
                    response
                };
                let full = if !response.trim().is_empty() {
                    response
                } else {
                    std::mem::take(&mut self.streamed)
                };
                let (answer, cited) = match self.role {
                    Role::Search => split_sources(&full),
                    Role::Action => (full.as_str(), ""),
                };
                let answer = answer.trim().to_owned();
                if self.role == Role::Search && self.used_tool && answer.starts_with(ACTION_PREFIX)
                {
                    bail!(
                        "Arama sonucundan işlem başlatılamaz. Lütfen isteğinizi ayrıca belirtin."
                    );
                }
                merge_sources(
                    &mut self.sources,
                    &mut self.seen_urls,
                    extract_sources(cited),
                );
                merge_sources(
                    &mut self.sources,
                    &mut self.seen_urls,
                    extract_sources(&answer),
                );
                if answer.is_empty() {
                    bail!("Asistan boş yanıt döndürdü");
                }
                return Ok(Some(Reply {
                    answer,
                    sources: std::mem::take(&mut self.sources),
                }));
            }
        }
        Ok(None)
    }
}

fn read_reply(live: &mut Pipes, turn: &Request, role: Role) -> Result<Reply> {
    let mut builder = ReplyBuilder::new(turn, role);
    let mut line = String::new();
    loop {
        live.read_line(&mut line)?;
        turn.check_current()?;
        let Some(item) = parse_stream_line(&line) else {
            continue;
        };
        let item = match item {
            StreamItem::Result {
                status,
                response,
                error,
            } if status != "SUCCESS" && error.trim().is_empty() => StreamItem::Result {
                status,
                response,
                error: live.stderr(),
            },
            item => item,
        };
        if let Some(reply) = builder.push(item)? {
            return Ok(reply);
        }
    }
}

/// Maps an ACP session update to the events shared with stream-json.
fn parse_acp_update(update: &Value) -> Option<StreamItem> {
    match update.get("sessionUpdate")?.as_str()? {
        "agent_message_chunk" => {
            let content = update.get("content")?;
            if content.get("type").and_then(Value::as_str) != Some("text") {
                return None;
            }
            let text = content.get("text")?.as_str()?;
            (!text.is_empty()).then(|| StreamItem::TextDelta(text.to_owned()))
        }
        "tool_call" => {
            let tool = update.get("name").and_then(Value::as_str).unwrap_or("");
            let parameters = update
                .get("rawInput")
                .or_else(|| update.get("args"))
                .cloned()
                .unwrap_or(Value::Null);
            Some(StreamItem::Activity(format_tool_activity(
                tool,
                Some(&json!({"parameters": parameters})),
            )))
        }
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum StreamItem {
    Activity(String),
    ToolSources(Vec<Source>),
    TextDelta(String),
    Result {
        status: String,
        response: String,
        error: String,
    },
}

fn parse_stream_line(line: &str) -> Option<StreamItem> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return None;
    }
    let value: Value = serde_json::from_str(trimmed).ok()?;
    let event = value.get("event")?.as_str()?;

    match event {
        "step_update" => {
            let step = value.get("step_update")?;
            let step_type = step.get("step_type").and_then(Value::as_str).unwrap_or("");
            let state = step.get("state").and_then(Value::as_str).unwrap_or("");
            match step_type {
                "agent_response" => {
                    let delta = step.get("text_delta").and_then(Value::as_str)?;
                    if delta.is_empty() {
                        None
                    } else {
                        Some(StreamItem::TextDelta(delta.to_owned()))
                    }
                }
                "tool" => {
                    let tool_name = step
                        .get("tool_name")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            step.get("tool_info")
                                .and_then(|info| info.get("name"))
                                .and_then(Value::as_str)
                        })
                        .unwrap_or("");
                    if state == "ACTIVE" {
                        Some(StreamItem::Activity(format_tool_activity(
                            tool_name,
                            step.get("tool_info"),
                        )))
                    } else if state == "DONE" && tool_name == "search_web" {
                        let output = step
                            .get("tool_info")
                            .and_then(|info| info.get("output"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let sources = extract_sources(output);
                        if sources.is_empty() {
                            None
                        } else {
                            Some(StreamItem::ToolSources(sources))
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        "result" => {
            let result = value.get("result")?;
            let status = result
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("ERROR")
                .to_owned();
            let response = result
                .get("response")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let error = result
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            Some(StreamItem::Result {
                status,
                response,
                error,
            })
        }
        _ => None,
    }
}

fn merge_sources(target: &mut Vec<Source>, seen: &mut HashSet<String>, incoming: Vec<Source>) {
    for source in incoming {
        if target.len() >= MAX_SOURCES {
            break;
        }
        if seen.insert(source.url.clone()) {
            target.push(source);
        }
    }
}

pub fn extract_sources(text: &str) -> Vec<Source> {
    let mut sources = Vec::new();
    let mut seen = HashSet::new();

    // First extract Markdown links: [label](https://...)
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() && sources.len() < MAX_SOURCES {
        if bytes[i] == b'['
            && let Some(close_bracket) = text[i + 1..].find(']')
        {
            let label_start = i + 1;
            let label_end = label_start + close_bracket;
            let after_bracket = label_end + 1;
            if text.as_bytes().get(after_bracket) == Some(&b'(')
                && let Some(close_paren) = text[after_bracket + 1..].find(')')
            {
                let url_start = after_bracket + 1;
                let url_end = url_start + close_paren;
                let raw_label = text[label_start..label_end].trim();
                let raw_url = clean_url(text[url_start..url_end].trim());
                if is_http_url(&raw_url) && seen.insert(raw_url.clone()) {
                    let label = if !raw_label.is_empty()
                        && !raw_label.starts_with("http://")
                        && !raw_label.starts_with("https://")
                        && raw_label.chars().count() <= 32
                    {
                        raw_label.to_owned()
                    } else {
                        host_label(&raw_url)
                    };
                    sources.push(Source {
                        label,
                        url: raw_url,
                    });
                }
                i = url_end + 1;
                continue;
            }
        }
        i += 1;
    }

    // Also capture standalone https:// URLs if we have room.
    for token in text.split_whitespace() {
        if sources.len() >= MAX_SOURCES {
            break;
        }
        let cleaned = clean_url(token);
        if is_http_url(&cleaned) && seen.insert(cleaned.clone()) {
            let label = host_label(&cleaned);
            sources.push(Source {
                label,
                url: cleaned,
            });
        }
    }

    sources
}

fn clean_url(raw: &str) -> String {
    raw.trim_matches(|c: char| {
        matches!(
            c,
            '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | '.' | ';' | ':'
        )
    })
    .to_owned()
}

fn is_http_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://")) && url.len() > 10
}

fn host_label(url: &str) -> String {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let host = rest.split('/').next().unwrap_or(rest);
    let host = host.split(':').next().unwrap_or(host);
    host.strip_prefix("www.").unwrap_or(host).to_owned()
}

pub fn format_error(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("please sign in")
        || lower.contains("authentication required")
        || lower.contains("not signed in")
        || lower.contains("unauthenticated")
    {
        return "Antigravity oturumu kapalı. Terminalde `agy login` çalıştırıp tekrar deneyin."
            .into();
    }
    if lower.contains("invalid model selection") || lower.contains("unknown model id") {
        return "Seçili asistan modeli bu Antigravity hesabında kullanılamıyor. Ayarlardan başka bir model seçin.".into();
    }
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Asistan yanıt veremedi.");
    first_line.chars().take(220).collect()
}

/// Bash stand-in for `agy`. `acp` runs for each Hydrogen prompt with the
/// JSON-RPC line in `$line` and the prompt count in `$turn`; it may call
/// `say TEXT` and `tool NAME QUERY`. `operator` runs for each stream-json
/// line sent to Neon, also in `$line`. Arguments and input go to `./log`.
#[cfg(test)]
pub(crate) fn mock_agy(acp: &str, operator: &str) -> String {
    format!(
        r#"#!/usr/bin/env bash
set -eu
echo "$*" >> log
say() {{ printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"s1","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"%s"}}}}}}}}\n' "$1"; }}
tool() {{ printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"s1","update":{{"sessionUpdate":"tool_call","toolCallId":"t1","name":"%s","status":"in_progress","rawInput":{{"query":"%s"}}}}}}}}\n' "$1" "$2"; }}
if [[ " $* " == *" acp "* ]]; then
  turn=0
  while IFS= read -r line; do
    echo "$line" >> log
    id=$(sed -n 's/^{{"jsonrpc":"2.0","id":\([0-9]*\),.*/\1/p' <<<"$line")
    [[ -z "$id" ]] && continue
    case "$line" in
      *'"method":"initialize"'*) printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":1}}}}\n' "$id" ;;
      *'"method":"session/new"'*) printf '{{"jsonrpc":"2.0","id":%s,"result":{{"sessionId":"s1"}}}}\n' "$id" ;;
      *'"method":"session/prompt"'*)
        turn=$((turn + 1))
        {acp}
        printf '{{"jsonrpc":"2.0","id":%s,"result":{{"stopReason":"end_turn"}}}}\n' "$id" ;;
      *) printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id" ;;
    esac
  done
  exit 0
fi
while IFS= read -r line; do
  echo "$line" >> log
  {operator}
done
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    #[test]
    fn parses_stream_json_tool_delta_and_result_events() {
        assert_eq!(
            parse_stream_line(
                r#"{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"tool","tool_name":"search_web","tool_info":{"name":"search_web","parameters":{"query":"dolar kuru"}}}}"#
            ),
            Some(StreamItem::Activity("Web’de aranıyor: dolar kuru".into()))
        );
        assert_eq!(
            parse_stream_line(
                r#"{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"agent_response","text_delta":"Merhaba "}}"#
            ),
            Some(StreamItem::TextDelta("Merhaba ".into()))
        );
        assert_eq!(
            parse_stream_line(
                r#"{"event":"step_update","step_update":{"state":"DONE","step_type":"tool","tool_name":"search_web","tool_info":{"output":"Sources:\n[1] [tcmb.gov.tr](https://www.tcmb.gov.tr/kurlar)\n"}}}"#
            ),
            Some(StreamItem::ToolSources(vec![Source {
                label: "tcmb.gov.tr".into(),
                url: "https://www.tcmb.gov.tr/kurlar".into(),
            }]))
        );
        assert_eq!(
            parse_stream_line(
                r#"{"event":"result","result":{"status":"SUCCESS","response":"Merhaba dünya"}}"#
            ),
            Some(StreamItem::Result {
                status: "SUCCESS".into(),
                response: "Merhaba dünya".into(),
                error: String::new(),
            })
        );
    }

    #[test]
    fn extracts_deduplicated_sources_and_formats_auth_errors() {
        let sources = extract_sources(
            "Detaylar [TCMB](https://www.tcmb.gov.tr/kurlar) ve https://www.tcmb.gov.tr/kurlar ile https://wikipedia.org/wiki/Rust.",
        );
        assert_eq!(
            sources,
            vec![
                Source {
                    label: "TCMB".into(),
                    url: "https://www.tcmb.gov.tr/kurlar".into(),
                },
                Source {
                    label: "wikipedia.org".into(),
                    url: "https://wikipedia.org/wiki/Rust".into(),
                },
            ]
        );
        assert!(
            format_error("Error: Please sign in to view available models.").contains("agy login")
        );
    }

    #[test]
    fn persistent_worker_handles_multi_turn_streaming_and_reset() {
        let root = std::env::temp_dir().join(format!(
            "just-whisper-assistant-test-{}-{}",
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
            mock_agy(
                r#"tool search_web "test sorgu"; say "Tur $turn: "; say "tamam\nJW_SOURCES [example.com](https://example.com/a)""#,
                "",
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&mock_bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_bin, perms).unwrap();

        let workspace = root.join("workspace");
        let (tx, rx) = mpsc::channel();
        let assistant = Assistant::spawn_with(
            mock_bin,
            workspace.clone(),
            Arc::new(|_| bail!("No screen")),
            tx,
        );

        // Turn 1
        let g1 = assistant.ask("İlk soru".into(), None, "gemini-4-hydrogen", "low");
        let mut done1 = None;
        let mut saw_activity = false;
        while let Ok(update) = rx.recv_timeout(Duration::from_secs(3)) {
            match update {
                AssistantUpdate::Activity { generation, text } if generation == g1 => {
                    assert!(text.contains("test sorgu"));
                    saw_activity = true;
                }
                AssistantUpdate::Done {
                    generation,
                    answer,
                    sources,
                    approval_required: false,
                } if generation == g1 => {
                    done1 = Some((answer, sources));
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_activity);
        let (answer1, sources1) = done1.expect("turn 1 done");
        assert_eq!(answer1, "Tur 1: tamam");
        assert_eq!(sources1.len(), 1);
        assert_eq!(sources1[0].label, "example.com");

        // Follow-up reuses the same process (turn becomes 2).
        let g2 = assistant.ask("İkinci soru".into(), None, "gemini-4-hydrogen", "low");
        let mut answer2 = None;
        while let Ok(update) = rx.recv_timeout(Duration::from_secs(3)) {
            if let AssistantUpdate::Done {
                generation, answer, ..
            } = update
                && generation == g2
            {
                answer2 = Some(answer);
                break;
            }
        }
        assert_eq!(answer2.as_deref(), Some("Tur 2: tamam"));

        // Reset starts a fresh process (turn resets back to 1).
        assistant.reset();
        let g3 = assistant.ask("Yeni sohbet".into(), None, "gemini-4-hydrogen", "low");
        let mut answer3 = None;
        while let Ok(update) = rx.recv_timeout(Duration::from_secs(3)) {
            if let AssistantUpdate::Done {
                generation, answer, ..
            } = update
                && generation == g3
            {
                answer3 = Some(answer);
                break;
            }
        }
        assert_eq!(answer3.as_deref(), Some("Tur 1: tamam"));

        // Custom agent definition is written inside the isolated workspace.
        assert!(
            workspace
                .join(".agents/agents/just-whisper-assistant.md")
                .is_file()
        );

        assistant.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
#[path = "assistant/tests.rs"]
mod action_tests;
