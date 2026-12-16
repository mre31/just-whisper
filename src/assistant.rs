mod activity;
mod consent;

use crate::config;
use activity::format_tool_activity;
use anyhow::{Context, Result, bail};
use consent::Consent;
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssistantUpdate {
    ToolAccess {
        generation: u64,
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
        generation: u64,
        question: String,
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

#[derive(Clone)]
pub struct Assistant {
    sender: Sender<WorkerCommand>,
    generation: Arc<AtomicU64>,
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
        Self::spawn_with(resolve_agy_binary(), workspace_dir(), updates)
    }

    pub fn spawn_with(
        binary: PathBuf,
        workspace: PathBuf,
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
                receiver,
                updates,
                worker_gen,
                worker_child,
            );
        });

        Self {
            sender,
            generation,
            children,
        }
    }

    pub fn prewarm(&self, model: &str, effort: &str) {
        let _ = self.sender.send(WorkerCommand::Prewarm {
            model: model.trim().to_owned(),
            effort: effort.trim().to_owned(),
        });
    }

    pub fn ask(&self, question: String, model: &str, effort: &str) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        // Cancel an active operator without losing the parked Hydrogen chat.
        self.children.action.stop();
        if self.children.reading_search.load(Ordering::SeqCst) {
            self.children.search.stop();
        }
        let _ = self.sender.send(WorkerCommand::Ask {
            generation,
            question,
            model: model.trim().to_owned(),
            effort: effort.trim().to_owned(),
        });
        generation
    }

    pub fn reset(&self) {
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

struct LiveProcess {
    model: String,
    effort: String,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr: Arc<Mutex<String>>,
}

fn spawn_process(
    binary: &Path,
    workspace: &Path,
    model: &str,
    effort: &str,
    slot: &ChildSlot,
    role: Role,
) -> Result<LiveProcess> {
    ensure_agent_workspace(workspace)?;
    trace!("assistant.spawn model={model} effort={effort}");

    let mut command = Command::new(binary);
    crate::process::stop_with_parent(&mut command);
    command
        .process_group(0)
        .current_dir(workspace)
        .args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--disable-slash-commands",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    match role {
        Role::Search => command.args(["--agent", AGENT_NAME, "--settings", SEARCH_SETTINGS]),
        // Use the stock AGY agent with its complete tool set. No custom
        // tool list, inherited search restrictions or search model effort.
        Role::Action => command.args(["--settings", ACTION_SETTINGS]),
    };
    if !model.is_empty() {
        command.args(["--model", model]);
    }
    if !effort.is_empty() {
        command.args(["--effort", effort]);
    }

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

    Ok(LiveProcess {
        model: model.to_owned(),
        effort: effort.to_owned(),
        stdin,
        stdout: BufReader::new(stdout),
        stderr,
    })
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
    children: Arc<Children>,
    search: Option<LiveProcess>,
    approved: bool,
    pending: Option<Task>,
    previous_result: Option<String>,
    recent: VecDeque<(String, String)>,
    reconnect: bool,
}

impl Chat {
    fn search_session(&mut self, model: &str, effort: &str) -> Result<&mut LiveProcess> {
        if !self.search.as_ref().is_some_and(|live| {
            live.model == model && live.effort == effort && self.children.search.alive()
        }) {
            self.children.search.stop();
            self.reconnect = !self.recent.is_empty();
            self.search = Some(spawn_process(
                &self.binary,
                &self.workspace,
                model,
                effort,
                &self.children.search,
                Role::Search,
            )?);
        }
        Ok(self.search.as_mut().unwrap())
    }

    fn ask(
        &mut self,
        turn: &Request,
        mut question: String,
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

        self.children.reading_search.store(true, Ordering::SeqCst);
        turn.check_current()?;
        self.search_session(model, effort)?;
        let input = self.search_input(&question);
        let live = self.search.as_mut().unwrap();
        if let Err(error) = send_input(live, &input, turn) {
            // Only retry search. Replaying an operator request could repeat a change.
            turn.check_current()?;
            let detail = live.stderr.lock().unwrap().trim().to_owned();
            if !detail.is_empty() {
                bail!("{detail}");
            }
            self.search = None;
            self.search_session(model, effort)?;
            let input = self.search_input(&question);
            send_input(self.search.as_mut().unwrap(), &input, turn)
                .with_context(|| format!("Asistana soru gönderilemedi: {error}"))?;
        }
        let reply = read_reply(self.search.as_mut().unwrap(), turn, Role::Search)?;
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
            generation: turn.generation,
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
            "",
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
    receiver: mpsc::Receiver<WorkerCommand>,
    updates: Sender<AssistantUpdate>,
    generation_counter: Arc<AtomicU64>,
    children: Arc<Children>,
) {
    let mut chat = Chat {
        binary,
        workspace,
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
                generation,
                question,
                model,
                effort,
            } => {
                let turn = Request {
                    generation,
                    counter: &generation_counter,
                    updates: &updates,
                };
                let prompt: String = question.chars().take(2048).collect();
                let result = turn
                    .check_current()
                    .and_then(|()| chat.ask(&turn, question, &model, &effort));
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

fn send_input(live: &mut LiveProcess, question: &str, turn: &Request) -> Result<()> {
    let payload = json!({"event": "user", "message": {"content": question}});
    // A reset may have happened during process startup.
    turn.check_current()?;
    writeln!(live.stdin, "{payload}")?;
    live.stdin.flush()?;
    Ok(())
}

fn read_reply(live: &mut LiveProcess, turn: &Request, role: Role) -> Result<Reply> {
    let mut streamed = String::new();
    let mut progress = activity::Progress::default();
    let mut used_tool = false;
    let mut sources = Vec::<Source>::new();
    let mut seen_urls = HashSet::<String>::new();
    let mut line = String::new();

    loop {
        line.clear();
        let read = live
            .stdout
            .read_line(&mut line)
            .context("Asistan yanıtı okunamadı")?;
        turn.check_current()?;
        if read == 0 {
            let stderr_text = live.stderr.lock().unwrap().trim().to_owned();
            if !stderr_text.is_empty() {
                bail!("{stderr_text}");
            }
            bail!("Antigravity oturumu sonuç alınamadan kapandı");
        }

        let Some(item) = parse_stream_line(&line) else {
            continue;
        };

        match item {
            StreamItem::Activity(text) => {
                used_tool = true;
                trace!("assistant.activity");
                progress.flush(&mut streamed);
                turn.activity(progress.for_tool(text));
            }
            StreamItem::ToolSources(found) => {
                used_tool = true;
                if role == Role::Search {
                    merge_sources(&mut sources, &mut seen_urls, found);
                }
            }
            StreamItem::TextDelta(delta) => {
                let before = streamed.len();
                if role == Role::Action {
                    progress.push(&delta, &mut streamed);
                } else {
                    streamed.push_str(&delta);
                }
                let start = streamed.trim_start();
                if streamed.len() != before
                    && !REVOKE.starts_with(start)
                    && !start.starts_with(REVOKE)
                    && !(role == Role::Search
                        && (ACTION_PREFIX.starts_with(start) || start.starts_with(ACTION_PREFIX)))
                {
                    let _ = turn.updates.send(AssistantUpdate::Delta {
                        generation: turn.generation,
                        text: streamed.clone(),
                    });
                }
            }
            StreamItem::Result {
                status,
                response,
                error,
            } => {
                trace!("assistant.turn_done status={status}");
                if status == "SUCCESS" {
                    progress.flush(&mut streamed);
                    let response = if role == Role::Action {
                        activity::answer_only(&response)
                    } else {
                        response
                    };
                    let answer = if !response.trim().is_empty() {
                        response.trim().to_owned()
                    } else {
                        streamed.trim().to_owned()
                    };
                    if role == Role::Search && used_tool && answer.starts_with(ACTION_PREFIX) {
                        bail!(
                            "Arama sonucundan işlem başlatılamaz. Lütfen isteğinizi ayrıca belirtin."
                        );
                    }
                    merge_sources(&mut sources, &mut seen_urls, extract_sources(&answer));
                    if answer.is_empty() {
                        bail!("Asistan boş yanıt döndürdü");
                    }
                    return Ok(Reply { answer, sources });
                }
                let detail = if !error.trim().is_empty() {
                    error
                } else {
                    live.stderr
                        .lock()
                        .map(|s| s.trim().to_owned())
                        .unwrap_or_default()
                };
                if detail.is_empty() {
                    bail!("Asistan yanıt veremedi ({status})");
                }
                bail!("{detail}");
            }
        }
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
    if lower.contains("invalid model selection") {
        return "Seçili asistan modeli bu Antigravity hesabında kullanılamıyor. Ayarlardan başka bir model seçin.".into();
    }
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Asistan yanıt veremedi.");
    first_line.chars().take(220).collect()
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
            r#"#!/usr/bin/env bash
set -euo pipefail
printf '{"event":"init","conversation_id":"conv-1","init":{"cwd":"%s","tools":["search_web"]}}\n' "$PWD"
turn=0
while IFS= read -r line; do
  turn=$((turn + 1))
  printf '{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"tool","tool_name":"search_web","tool_info":{"name":"search_web","parameters":{"query":"test sorgu"}}}}\n'
  printf '{"event":"step_update","step_update":{"state":"DONE","step_type":"tool","tool_name":"search_web","tool_info":{"output":"[1] [example.com](https://example.com/a)"}}}\n'
  printf '{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"agent_response","text_delta":"Tur %d: "}}\n' "$turn"
  printf '{"event":"step_update","step_update":{"state":"DONE","step_type":"agent_response","text_delta":"tamam"}}\n'
  printf '{"event":"result","result":{"status":"SUCCESS","response":"Tur %d: tamam"}}\n' "$turn"
done
"#,
        )
        .unwrap();
        let mut perms = std::fs::metadata(&mock_bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_bin, perms).unwrap();

        let workspace = root.join("workspace");
        let (tx, rx) = mpsc::channel();
        let assistant = Assistant::spawn_with(mock_bin, workspace.clone(), tx);

        // Turn 1
        let g1 = assistant.ask("İlk soru".into(), "gemini-4-hydrogen", "low");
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
        let g2 = assistant.ask("İkinci soru".into(), "gemini-4-hydrogen", "low");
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
        let g3 = assistant.ask("Yeni sohbet".into(), "gemini-4-hydrogen", "low");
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
