//! Keeps the user's voice away from other applications while Just Whisper
//! records. Recording streams of other programs that read a microphone are
//! muted through PipeWire for the length of a take and restored afterwards.
//! The microphone itself stays on, so Just Whisper still hears everything.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{
    fs,
    path::PathBuf,
    sync::mpsc::{self, RecvTimeoutError, Sender},
    time::Duration,
};

/// New recording streams can appear while the user speaks.
const RESCAN: Duration = Duration::from_millis(250);

/// One PipeWire node. `serial` never repeats, while ids are reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Stream {
    pub id: u32,
    pub serial: u64,
}

/// Recording streams that read a microphone and belong to another program.
/// `ours` tells whether a process ID is this app or one of its children.
pub fn listeners(dump: &Value, ours: &dyn Fn(u32) -> bool) -> Vec<(Stream, bool)> {
    let objects = dump.as_array().map(Vec::as_slice).unwrap_or_default();
    let props = |object: &Value| object.pointer("/info/props").cloned().unwrap_or_default();
    let is_node = |object: &&Value| object["type"] == "PipeWire:Interface:Node";
    let class = |object: &Value| {
        props(object)["media.class"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    };
    let number = |value: &Value| {
        value
            .as_u64()
            .or_else(|| value.as_str()?.parse().ok())
            .map(|pid| pid as u32)
    };
    // Native PipeWire streams (PipeWire 1.6 and later) carry the process ID
    // only on their client object, not on the node itself.
    let pid = |object: &Value| {
        let props = props(object);
        number(&props["application.process.id"]).or_else(|| {
            let client = number(&props["client.id"])?;
            let client = objects.iter().find(|candidate| {
                candidate["type"] == "PipeWire:Interface:Client"
                    && candidate["id"].as_u64() == Some(u64::from(client))
            })?;
            let props = client.pointer("/info/props")?;
            number(&props["application.process.id"]).or_else(|| number(&props["pipewire.sec.pid"]))
        })
    };

    // Programs that also publish an audio device are effects or routing
    // tools (EasyEffects, loopbacks). Muting their input would silence the
    // device Just Whisper itself may be recording from.
    let devices: Vec<u32> = objects
        .iter()
        .filter(is_node)
        .filter(|node| class(node).starts_with("Audio/"))
        .filter_map(pid)
        .collect();
    let microphones: Vec<u64> = objects
        .iter()
        .filter(is_node)
        .filter(|node| class(node).starts_with("Audio/Source"))
        .filter_map(|node| node["id"].as_u64())
        .collect();
    let duplex: Vec<u64> = objects
        .iter()
        .filter(is_node)
        .filter(|node| class(node) == "Audio/Duplex")
        .filter_map(|node| node["id"].as_u64())
        .collect();
    // Duplex nodes can expose playback-monitor ports too. Only accept a
    // positively identified capture output, never a known monitor.
    let duplex_capture_ports: Vec<(u64, u64)> = objects
        .iter()
        .filter(|object| object["type"] == "PipeWire:Interface:Port")
        .filter_map(|port| {
            let props = props(port);
            let node = u64::from(number(&props["node.id"])?);
            let boolean = |value: &Value| value.as_bool().or_else(|| value.as_str()?.parse().ok());
            let monitor = boolean(&props["port.monitor"]);
            let physical = boolean(&props["port.physical"]) == Some(true);
            let output = [
                port["info"]["direction"].as_str(),
                props["port.direction"].as_str(),
            ]
            .into_iter()
            .flatten()
            .any(|direction| matches!(direction, "out" | "output"));
            let id = port["id"].as_u64()?;
            (duplex.contains(&node)
                && output
                && monitor != Some(true)
                && (physical || monitor == Some(false)))
            .then_some((node, id))
        })
        .collect();
    let reads_microphone = |id: u64| {
        objects.iter().any(|link| {
            link["type"] == "PipeWire:Interface:Link"
                && link.pointer("/info/input-node-id").and_then(Value::as_u64) == Some(id)
                && link
                    .pointer("/info/output-node-id")
                    .and_then(Value::as_u64)
                    .is_some_and(|source| {
                        microphones.contains(&source)
                            || link
                                .pointer("/info/output-port-id")
                                .and_then(Value::as_u64)
                                .is_some_and(|port| duplex_capture_ports.contains(&(source, port)))
                    })
        })
    };

    objects
        .iter()
        .filter(is_node)
        .filter(|node| class(node) == "Stream/Input/Audio")
        .filter(|node| {
            let props = props(node);
            props.get("node.link-group").is_none()
                && pid(node).is_some_and(|pid| !ours(pid) && !devices.contains(&pid))
        })
        .filter_map(|node| {
            let id = node["id"].as_u64()?;
            let serial = props(node)["object.serial"].as_u64()?;
            if !reads_microphone(id) {
                return None;
            }
            let muted = node_mute(node) == Some(true);
            Some((
                Stream {
                    id: id as u32,
                    serial,
                },
                muted,
            ))
        })
        .collect()
}

fn node_mute(node: &Value) -> Option<bool> {
    node.pointer("/info/params/Props")?
        .as_array()?
        .iter()
        .filter_map(|props| props["mute"].as_bool())
        .max()
}

fn dump() -> Result<Value> {
    let output = crate::process::bounded("pw-dump", &[], None, Duration::from_secs(2))
        .context("pw-dump çalıştırılamadı")?;
    if !output.status.success() {
        bail!(
            "pw-dump: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let graph: Value =
        serde_json::from_slice(&output.stdout).context("PipeWire durumu okunamadı")?;
    anyhow::ensure!(graph.is_array(), "PipeWire akış listesi okunamadı");
    Ok(graph)
}

fn set_mute(stream: Stream, mute: bool) -> Result<()> {
    let id = stream.id.to_string();
    let output = crate::process::bounded(
        "wpctl",
        &["set-mute", &id, if mute { "1" } else { "0" }],
        None,
        Duration::from_millis(500),
    )
    .context("wpctl çalıştırılamadı")?;
    if !output.status.success() {
        bail!("wpctl: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

fn is_ours(pid: u32) -> bool {
    let me = std::process::id();
    pid == me
        || fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                // The command name may contain spaces; fields resume after ')'.
                let rest = stat.rsplit_once(')')?.1;
                rest.split_whitespace().nth(1)?.parse::<u32>().ok()
            })
            == Some(me)
}

/// Where muted streams are remembered, so a crash mid-take is undone at the
/// next start. The runtime directory is cleared at logout with the streams.
fn ledger() -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    Some(PathBuf::from(dir).join("just-whisper-muted-streams.json"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Preparing,
    Active,
    Unavailable,
    Off,
    RestorePending,
    Restored,
}

#[derive(Default)]
struct Guard {
    ledger: Option<PathBuf>,
    active: Vec<Stream>,
    recovery: Vec<Stream>,
}

impl Guard {
    fn open(path: Option<PathBuf>) -> Result<Self> {
        let recovery = if let Some(path) = &path {
            match fs::read(path) {
                Ok(data) => {
                    serde_json::from_slice(&data).context("Mikrofon kurtarma listesi okunamadı")?
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(error) => return Err(error.into()),
            }
        } else {
            Vec::new()
        };
        Ok(Self {
            ledger: path,
            recovery,
            active: Vec::new(),
        })
    }

    fn persist(&self) -> Result<()> {
        use std::{
            io::{ErrorKind, Write},
            os::unix::fs::OpenOptionsExt,
            sync::atomic::{AtomicU64, Ordering},
        };
        static NEXT: AtomicU64 = AtomicU64::new(0);

        let path = self
            .ledger
            .as_ref()
            .context("XDG_RUNTIME_DIR ayarlanmadı")?;
        let mut streams = self.recovery.clone();
        for stream in &self.active {
            if !streams.contains(stream) {
                streams.push(*stream);
            }
        }
        if streams.is_empty() {
            return match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.into()),
            };
        }

        let tmp = path.with_extension(format!(
            "{}.{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let result = (|| -> Result<()> {
            file.write_all(&serde_json::to_vec(&streams)?)?;
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }

    fn scan(
        &mut self,
        observed: Vec<(Stream, bool)>,
        still_active: impl Fn() -> bool,
        set: impl Fn(Stream, bool) -> Result<()>,
    ) -> Result<()> {
        let mut first_error = None;
        for (stream, muted) in observed {
            if !still_active() {
                break;
            }
            // Streams the user already muted stay theirs to unmute.
            if muted {
                continue;
            }
            let new = !self.active.contains(&stream);
            if new {
                self.active.push(stream);
            }
            // Record intent *before* muting, so a process crash between wpctl
            // and the next write does not lose a stream we may have muted.
            if let Err(error) = self.persist() {
                if new {
                    self.active.retain(|current| *current != stream);
                }
                first_error.get_or_insert(error);
                continue;
            }
            if !still_active() {
                if new {
                    self.active.retain(|current| *current != stream);
                    if let Err(error) = self.persist() {
                        first_error.get_or_insert(error);
                    }
                }
                break;
            }
            if let Err(error) = set(stream, true) {
                // A timeout can still mean wpctl changed the stream. Keep the
                // recovery entry but do not skip unrelated listeners.
                first_error.get_or_insert(error);
            } else {
                trace!("mic_guard.mute id={} serial={}", stream.id, stream.serial);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn prepare_restore(&mut self) {
        for stream in self.active.drain(..) {
            if !self.recovery.contains(&stream) {
                self.recovery.push(stream);
            }
        }
    }

    fn restore(
        &mut self,
        present: &[(Stream, Option<bool>)],
        still_idle: impl Fn() -> bool,
        set: impl Fn(Stream, bool) -> Result<()>,
    ) -> Result<()> {
        let old = self.recovery.clone();
        let mut failed = None;
        self.recovery.retain(|stream| {
            // Compare serial as well as ID: a new app may reuse an old ID.
            let Some((_, mute)) = present.iter().find(|(present, _)| stream == present) else {
                return false;
            };
            if *mute == Some(false) {
                return false;
            }
            if !still_idle() {
                return true;
            }
            if let Err(error) = set(*stream, false) {
                failed.get_or_insert_with(|| {
                    error.context(format!(
                        "Mikrofon akışı {} (seri {})",
                        stream.id, stream.serial
                    ))
                });
                true
            } else {
                false
            }
        });
        if self.recovery != old
            && let Err(error) = self.persist()
        {
            // Retry the journal update even if wpctl already succeeded.
            self.recovery = old;
            return Err(error);
        }
        failed.map_or(Ok(()), Err)
    }
}

fn nodes(dump: &Value) -> Vec<(Stream, Option<bool>)> {
    dump.as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|object| object["type"] == "PipeWire:Interface:Node")
        .filter_map(|object| {
            Some((
                Stream {
                    id: object["id"].as_u64()? as u32,
                    serial: object.pointer("/info/props/object.serial")?.as_u64()?,
                },
                node_mute(object),
            ))
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Wake {
    Changed(u64),
    Close,
}

pub struct Control {
    requested: std::sync::Arc<std::sync::atomic::AtomicU64>,
    wake: Sender<Wake>,
    join: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Control {
    pub fn set(&self, take: u64) {
        use std::sync::atomic::Ordering;
        self.requested.store(take, Ordering::SeqCst);
        let _ = self.wake.send(Wake::Changed(take));
    }

    pub fn close(&self) {
        use std::sync::atomic::Ordering;
        self.requested.store(0, Ordering::SeqCst);
        let _ = self.wake.send(Wake::Close);
        if let Some(worker) = self.join.lock().unwrap().take() {
            let _ = worker.join();
        }
    }

    #[cfg(test)]
    pub fn test_probe() -> (Self, mpsc::Receiver<u64>) {
        use std::sync::{Arc, Mutex, atomic::AtomicU64};
        let (wake, receive) = mpsc::channel();
        let (out, probe) = mpsc::channel();
        let join = std::thread::spawn(move || {
            while let Ok(Wake::Changed(take)) = receive.recv() {
                let _ = out.send(take);
            }
        });
        (
            Self {
                requested: Arc::new(AtomicU64::new(0)),
                wake,
                join: Mutex::new(Some(join)),
            },
            probe,
        )
    }
}

fn restore_notice(reported: &mut bool, pending: bool, failed: bool, idle: bool) -> Option<State> {
    if !pending && *reported {
        *reported = false;
        Some(State::Restored)
    } else if pending && failed && idle && !*reported {
        *reported = true;
        Some(State::RestorePending)
    } else {
        None
    }
}

/// Capture take IDs are nonzero; zero means re-open other microphone streams.
pub fn worker(events: Sender<crate::engine::Event>) -> Control {
    use crate::engine::Event;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    };

    if cfg!(test) {
        // Unit tests must never touch the developer's actual audio streams.
        #[cfg(test)]
        return Control::test_probe().0;
    }
    let (wake, receive) = mpsc::channel();
    let requested = Arc::new(AtomicU64::new(0));
    let latest = requested.clone();
    let join = std::thread::spawn(move || {
        let mut guard = Guard::open(ledger());
        if let Err(error) = &guard {
            trace!("mic_guard.ledger_failed error={error:#}");
        }
        let mut was_active = false;
        let mut reported = None;
        let mut restore_reported = false;
        let mut closed = false;
        let mut already_tried_idle = false;
        loop {
            if closed && already_tried_idle {
                break;
            }
            let take = latest.load(Ordering::SeqCst);
            if take != 0 && !closed {
                already_tried_idle = false;
                let status = match &mut guard {
                    Ok(guard) => dump().and_then(|graph| {
                        guard.scan(
                            listeners(&graph, &is_ours),
                            || latest.load(Ordering::SeqCst) == take,
                            set_mute,
                        )
                    }),
                    Err(error) => Err(anyhow::anyhow!("{error:#}")),
                };
                let state = match status {
                    Ok(()) => State::Active,
                    Err(error) => {
                        if reported != Some((take, State::Unavailable)) {
                            trace!("mic_guard.failed error={error:#}");
                        }
                        State::Unavailable
                    }
                };
                if latest.load(Ordering::SeqCst) == take && reported != Some((take, state)) {
                    reported = Some((take, state));
                    let _ = events.send(Event::MicGuard(take, state));
                }
                was_active = true;
            } else if let Ok(guard) = &mut guard {
                let deferred = std::cell::Cell::new(false);
                guard.prepare_restore();
                let result = if guard.recovery.is_empty() {
                    Ok(())
                } else {
                    dump().and_then(|graph| {
                        guard.restore(
                            &nodes(&graph),
                            || {
                                let idle = latest.load(Ordering::SeqCst) == 0;
                                if !idle {
                                    deferred.set(true);
                                }
                                idle
                            },
                            set_mute,
                        )
                    })
                };
                // If this pass was interrupted by a new take, a close before
                // that take gets processed still deserves one final idle pass.
                already_tried_idle = !deferred.get() && latest.load(Ordering::SeqCst) == 0;
                if let Err(error) = &result
                    && !restore_reported
                {
                    trace!("mic_guard.restore_failed error={error:#}");
                }
                if let Some(state) = restore_notice(
                    &mut restore_reported,
                    !guard.recovery.is_empty(),
                    result.is_err(),
                    latest.load(Ordering::SeqCst) == 0,
                ) {
                    let _ = events.send(Event::MicGuard(0, state));
                }
                if was_active {
                    reported = None;
                    was_active = false;
                }
            }
            if closed {
                break;
            }

            let pending = guard.as_ref().is_ok_and(|g| !g.recovery.is_empty());
            let command = if take != 0 {
                receive.recv_timeout(RESCAN)
            } else if pending {
                receive.recv_timeout(Duration::from_secs(1))
            } else {
                receive.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match command {
                Ok(Wake::Changed(request)) => {
                    // Coalesce stale events. The latest requested take controls
                    // muting even when a PipeWire command was slow.
                    if request != latest.load(Ordering::SeqCst) {
                        while let Ok(next) = receive.try_recv() {
                            if matches!(next, Wake::Close) {
                                latest.store(0, Ordering::SeqCst);
                                closed = true;
                                break;
                            }
                        }
                    }
                }
                Ok(Wake::Close) | Err(RecvTimeoutError::Disconnected) => {
                    latest.store(0, Ordering::SeqCst);
                    closed = true;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    });
    Control {
        requested,
        wake,
        join: Mutex::new(Some(join)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(id: u64, serial: u64, class: &str, pid: u64, extra: Value) -> Value {
        let mut props = json!({
            "media.class": class,
            "object.serial": serial,
            "application.process.id": pid,
        });
        props
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().cloned().unwrap_or_default());
        json!({"id": id, "type": "PipeWire:Interface:Node",
               "info": {"props": props, "params": {"Props": [{"mute": false}]}}})
    }

    fn link(from: u64, to: u64) -> Value {
        json!({"type": "PipeWire:Interface:Link",
               "info": {"output-node-id": from, "input-node-id": to}})
    }

    #[test]
    fn mutes_only_other_programs_that_read_a_microphone() {
        let mut muted_by_user = node(14, 114, "Stream/Input/Audio", 600, json!({}));
        muted_by_user["info"]["params"]["Props"][0]["mute"] = json!(true);
        let dump = json!([
            node(1, 101, "Audio/Source", 0, json!({})),
            node(2, 102, "Audio/Sink", 0, json!({})),
            // A call app reading the microphone.
            node(10, 110, "Stream/Input/Audio", 500, json!({})),
            link(1, 10),
            // Just Whisper's own ffmpeg.
            node(11, 111, "Stream/Input/Audio", 42, json!({})),
            link(1, 11),
            // A recorder of desktop audio reads a sink monitor, not the mic.
            node(12, 112, "Stream/Input/Audio", 700, json!({})),
            link(2, 12),
            // An effects app: its input feeds the virtual mic others read.
            node(13, 113, "Stream/Input/Audio", 800, json!({})),
            node(20, 120, "Audio/Source/Virtual", 800, json!({})),
            link(1, 13),
            // A loopback module.
            node(
                15,
                115,
                "Stream/Input/Audio",
                900,
                json!({"node.link-group": "loopback-1"})
            ),
            link(1, 15),
            // An app reading the effects app's virtual microphone.
            node(16, 116, "Stream/Input/Audio", 501, json!({})),
            link(20, 16),
            muted_by_user,
            link(1, 14),
        ]);
        let found = listeners(&dump, &|pid| pid == 42);
        assert_eq!(
            found,
            vec![
                (
                    Stream {
                        id: 10,
                        serial: 110
                    },
                    false
                ),
                (
                    Stream {
                        id: 16,
                        serial: 116
                    },
                    false
                ),
                (
                    Stream {
                        id: 14,
                        serial: 114
                    },
                    true
                ),
            ]
        );
    }

    #[test]
    #[ignore = "Creates virtual PipeWire devices and records from them"]
    fn real_listener_is_muted_and_restored() {
        use std::{
            process::{Command, Stdio},
            thread::sleep,
        };
        let spawn = |program: &str, args: &[&str]| {
            Command::new(program)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        };
        let mut loopback = spawn(
            "pw-loopback",
            &[
                "-m",
                "[ MONO ]",
                "--capture-props=media.class=Audio/Sink node.name=jw-test-sink audio.position=[MONO]",
                "--playback-props=media.class=Audio/Source node.name=jw-test-mic audio.position=[MONO]",
            ],
        );
        sleep(Duration::from_secs(1));
        let mut tone = spawn(
            "ffmpeg",
            &[
                "-nostdin",
                "-re",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=8",
                "-f",
                "pulse",
                "-device",
                "jw-test-sink",
                "tone",
            ],
        );
        let file = std::env::temp_dir().join(format!("jw-mic-guard-{}.raw", std::process::id()));
        let mut other = spawn(
            "ffmpeg",
            &[
                "-y",
                "-nostdin",
                "-f",
                "pulse",
                "-name",
                "JwGuardTest",
                "-i",
                "jw-test-mic",
                "-t",
                "5",
                "-ac",
                "1",
                "-ar",
                "8000",
                "-f",
                "f32le",
                file.to_str().unwrap(),
            ],
        );
        sleep(Duration::from_millis(1500));

        let pid = other.id();
        assert!(is_ours(pid), "children of this process count as ours");
        let (stream, muted) = listeners(&dump().unwrap(), &|_| false)
            .into_iter()
            .find(|(stream, _)| {
                dump().unwrap().as_array().unwrap().iter().any(|node| {
                    node["id"].as_u64() == Some(u64::from(stream.id))
                        && node
                            .pointer("/info/props/application.process.id")
                            .and_then(Value::as_u64)
                            == Some(u64::from(pid))
                })
            })
            .expect("the recorder reads the virtual microphone");
        assert!(!muted);
        set_mute(stream, true).unwrap();
        let ledger = file.with_extension("json");
        let mut guard = Guard::open(Some(ledger.clone())).unwrap();
        guard.active.push(stream);
        guard.persist().unwrap();
        sleep(Duration::from_millis(1500));
        guard.prepare_restore();
        guard
            .restore(&nodes(&dump().unwrap()), || true, set_mute)
            .unwrap();
        assert!(!ledger.exists());
        other.wait().unwrap();
        for child in [&mut tone, &mut loopback] {
            let _ = child.kill();
            let _ = child.wait();
        }

        let samples = crate::audio::decode_pcm(&fs::read(&file).unwrap());
        let _ = fs::remove_file(&file);
        let peaks: Vec<f32> = samples
            .chunks(2000)
            .map(|chunk| chunk.iter().fold(0.0f32, |peak, s| peak.max(s.abs())))
            .collect();
        eprintln!("quarter-second peaks: {peaks:.2?}");
        let first = peaks
            .iter()
            .position(|peak| *peak < 0.001)
            .expect("muted stretch");
        let last = peaks.iter().rposition(|peak| *peak < 0.001).unwrap();
        assert!(
            peaks[..first].iter().any(|peak| *peak > 0.05),
            "heard before muting"
        );
        assert!(
            peaks[last + 1..].iter().any(|peak| *peak > 0.05),
            "heard again after release"
        );
    }

    #[test]
    fn finds_process_ids_on_client_objects() {
        let client = |id: u64, pid: u64| {
            json!({"id": id, "type": "PipeWire:Interface:Client",
                   "info": {"props": {"application.process.id": pid}}})
        };
        let bare = |id: u64, serial: u64, class: &str, client: u64, extra: Value| {
            let mut node = node(id, serial, class, 0, extra);
            let props = node["info"]["props"].as_object_mut().unwrap();
            props.remove("application.process.id");
            props.insert("client.id".into(), json!(client));
            node
        };
        let dump = json!([
            client(30, 1),
            client(31, 500),
            client(32, 42),
            // A virtual microphone made by PipeWire's echo-cancel module.
            bare(
                40,
                140,
                "Stream/Input/Audio",
                30,
                json!({"node.link-group": "echo-cancel-1"})
            ),
            bare(
                41,
                141,
                "Audio/Source",
                30,
                json!({"node.link-group": "echo-cancel-1"})
            ),
            node(72, 172, "Audio/Source", 0, json!({})),
            link(72, 40),
            // A call app reading the virtual microphone.
            bare(50, 150, "Stream/Input/Audio", 31, json!({})),
            link(41, 50),
            // Just Whisper reading it too.
            bare(51, 151, "Stream/Input/Audio", 32, json!({})),
            link(41, 51),
        ]);
        assert_eq!(
            listeners(&dump, &|pid| pid == 42),
            vec![(
                Stream {
                    id: 50,
                    serial: 150
                },
                false
            )]
        );
    }

    #[test]
    fn mute_failure_does_not_skip_another_listener_or_lose_recovery() {
        let path =
            std::env::temp_dir().join(format!("jw-mute-ledger-test-{}.json", std::process::id()));
        let mut state = Guard::open(Some(path.clone())).unwrap();
        let a = Stream {
            id: 20,
            serial: 300,
        };
        let b = Stream {
            id: 21,
            serial: 301,
        };
        let other = Stream {
            id: a.id,
            serial: 400,
        };
        let attempted = std::cell::RefCell::new(Vec::new());
        let mute = |stream: Stream, mute: bool| {
            assert!(mute);
            attempted.borrow_mut().push(stream);
            if stream == a {
                bail!("synthetic mute failure")
            }
            Ok(())
        };
        assert!(
            state
                .scan(vec![(a, false), (b, false)], || true, mute)
                .is_err()
        );
        assert_eq!(*attempted.borrow(), [a, b]);
        state.prepare_restore();
        let error = state
            .restore(
                &[(a, Some(true)), (b, Some(true))],
                || true,
                |stream, mute| {
                    assert!(!mute);
                    if stream == a {
                        bail!("synthetic restore failure")
                    }
                    Ok(())
                },
            )
            .unwrap_err();
        assert!(format!("{error:#}").contains("synthetic restore failure"));
        assert_eq!(state.recovery, [a]);

        // A new take and a process restart both preserve A's pending restore.
        state
            .scan(
                vec![(a, true), (b, false)],
                || true,
                |stream, mute| {
                    assert_eq!(stream, b);
                    assert!(mute);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(Guard::open(Some(path.clone())).unwrap().recovery, [a, b]);
        state.prepare_restore();
        state
            .restore(
                &[(a, Some(true)), (b, Some(true))],
                || true,
                |stream, _| {
                    if stream == a {
                        bail!("still failing")
                    }
                    Ok(())
                },
            )
            .unwrap_err();
        let mut restarted = Guard::open(Some(path.clone())).unwrap();
        assert_eq!(restarted.recovery, [a]);
        // The old node vanished: never change a node reusing its numeric ID.
        restarted
            .restore(&[(other, Some(true))], || true, |_, _| unreachable!())
            .unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn a_new_capture_defers_restore_without_a_false_warning() {
        let path =
            std::env::temp_dir().join(format!("jw-mute-defer-test-{}.json", std::process::id()));
        let stream = Stream {
            id: 7,
            serial: 7001,
        };
        let mut guard = Guard::open(Some(path.clone())).unwrap();
        guard
            .scan(vec![(stream, false)], || true, |_, _| Ok(()))
            .unwrap();
        guard.prepare_restore();
        let present = [(stream, Some(true))];
        let mut reported = false;
        // A new take started while the worker was collecting the graph.
        let restore = guard.restore(&present, || false, |_, _| unreachable!());
        assert!(restore.is_ok());
        assert_eq!(guard.recovery, [stream]);
        assert_eq!(
            restore_notice(&mut reported, true, restore.is_err(), false),
            None
        );
        // Even if that take ends before publishing the status, deferment is not an error.
        assert_eq!(
            restore_notice(&mut reported, true, restore.is_err(), true),
            None
        );

        let failed = guard.restore(
            &present,
            || true,
            |_, _| anyhow::bail!("synthetic wpctl error"),
        );
        assert_eq!(
            restore_notice(&mut reported, true, failed.is_err(), true),
            Some(State::RestorePending)
        );
        assert_eq!(
            restore_notice(&mut reported, true, failed.is_err(), true),
            None
        );
        guard.restore(&present, || true, |_, _| Ok(())).unwrap();
        assert_eq!(
            restore_notice(&mut reported, !guard.recovery.is_empty(), false, true),
            Some(State::Restored)
        );
        assert!(!path.exists());
    }

    #[test]
    fn duplex_only_classifies_identified_capture_outputs() {
        let port = |id, props| json!({"id": id, "type": "PipeWire:Interface:Port", "info": {"direction": "output", "props": props}});
        let from = |port_id, target| {
            let mut link = link(1, target);
            link["info"]["output-port-id"] = json!(port_id);
            link
        };
        let graph = json!([
            node(1, 111, "Audio/Duplex", 0, json!({})),
            port(6, json!({"node.id": 1, "port.physical": "true"})),
            port(
                7,
                json!({"node.id": "1", "port.monitor": true, "port.physical": true})
            ),
            port(8, json!({"node.id": 1})),
            node(21, 121, "Stream/Input/Audio", 500, json!({})),
            node(22, 122, "Stream/Input/Audio", 600, json!({})),
            node(23, 123, "Stream/Input/Audio", 700, json!({})),
            from(6, 21),
            from(7, 22),
            from(8, 23)
        ]);
        assert_eq!(
            listeners(&graph, &|_| false),
            [(
                Stream {
                    id: 21,
                    serial: 121
                },
                false
            )]
        );
    }

    #[test]
    fn cancellation_before_wpctl_does_not_leave_a_restore_entry() {
        let path =
            std::env::temp_dir().join(format!("jw-mute-cancel-test-{}.json", std::process::id()));
        let mut state = Guard::open(Some(path.clone())).unwrap();
        let checks = std::cell::Cell::new(0);
        state
            .scan(
                vec![(Stream { id: 4, serial: 42 }, false)],
                || {
                    checks.set(checks.get() + 1);
                    checks.get() == 1
                },
                |_, _| unreachable!(),
            )
            .unwrap();
        assert!(state.active.is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn reads_string_process_ids_and_ignores_garbage() {
        let dump = json!([
            node(1, 101, "Audio/Source", 0, json!({})),
            node(
                10,
                110,
                "Stream/Input/Audio",
                0,
                json!({"application.process.id": "500"})
            ),
            link(1, 10),
        ]);
        assert_eq!(listeners(&dump, &|_| false).len(), 1);
        assert!(listeners(&json!({"not": "an array"}), &|_| false).is_empty());
    }
}
