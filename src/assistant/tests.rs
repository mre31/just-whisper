use super::*;
use std::{fs, os::unix::fs::PermissionsExt, time::Duration};

struct Fixture {
    root: PathBuf,
    assistant: Assistant,
    rx: mpsc::Receiver<AssistantUpdate>,
    shots: Arc<Mutex<Vec<u64>>>,
}

impl Fixture {
    fn new(real: bool) -> Self {
        let root = std::env::temp_dir().join(format!(
            "just-whisper-actions-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let binary = if real {
            resolve_agy_binary()
        } else {
            let path = root.join("mock-agy");
            fs::write(&path, mock_agy(MOCK_ACP, MOCK_OPERATOR)).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        let (tx, rx) = mpsc::channel();
        let shots = Arc::new(Mutex::new(Vec::new()));
        let taken = shots.clone();
        let capture: Capture = if real {
            Arc::new(screen::capture)
        } else {
            Arc::new(move |turn| {
                taken.lock().unwrap().push(turn);
                Ok(Shot {
                    mime: "image/png".into(),
                    data: b"PNG-DATA".to_vec(),
                })
            })
        };
        let assistant = Assistant::spawn_with(binary, root.join("workspace"), capture, tx);
        assistant.prewarm("gemini-4-hydrogen", "low");
        Self {
            root,
            assistant,
            rx,
            shots,
        }
    }

    fn ask(&self, question: &str) -> String {
        self.ask_about(question, None)
    }

    fn ask_about(&self, question: &str, screen: Option<u64>) -> String {
        let generation =
            self.assistant
                .ask(question.to_owned(), screen, "gemini-4-hydrogen", "low");
        loop {
            match self.rx.recv_timeout(Duration::from_secs(120)).unwrap() {
                AssistantUpdate::Done {
                    generation: id,
                    answer,
                    ..
                } if id == generation => return answer,
                AssistantUpdate::Delta { text, .. } => assert!(!text.contains("JW_")),
                AssistantUpdate::Activity { text, .. } => eprintln!("{text}"),
                AssistantUpdate::Error { message, .. } => panic!("{message}"),
                _ => {}
            }
        }
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("workspace/log")).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.assistant.shutdown();
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "Uses the signed-in AGY account and creates a marker in a temporary directory"]
fn real_neon_handoff() {
    let f = Fixture::new(true);
    assert!(
        f.ask("Bu sohbetin adı Kiraz. Sadece Kiraz diye yanıtla.")
            .contains("Kiraz")
    );
    let marker = f.root.join("test.txt");
    let question = format!(
        "Terminalde printf kullanarak {} dosyasına sadece test yaz. Başka hiçbir işlem yapma.",
        marker.display()
    );
    let prompt = f.ask(&question);
    assert!(prompt.contains("Önerilen işlem"), "{prompt}");
    assert!(!marker.exists());
    let answer = f.ask("Onaylıyorum.");
    eprintln!("{answer}");
    assert!(!answer.contains("JW_STATUS"));
    assert_eq!(fs::read_to_string(marker).unwrap().trim(), "test");
    assert!(f.ask("Yetkileri geri alıyorum.").contains("kaldırıldı"));
    let memory = f.ask("Sohbetimize hangi adı vermiştik ve az önce hangi dosyaya yazdık? Sadece sohbet geçmişinden yanıtla.");
    eprintln!("{memory}");
    assert!(memory.contains("Kiraz") && memory.contains("test.txt"));
    assert!(
        f.ask("Masaüstündeki dosyaları listele")
            .contains("Önerilen işlem")
    );
}

const MOCK_ACP: &str = r#"
        if [[ "$line" == *webden* ]]; then tool search_web web; fi
        if [[ "$line" == *klasör* ]]; then say "JW_"; say "ACTION Klasör oluştur."; else say "Bilgi."; fi
"#;

const MOCK_OPERATOR: &str = r#"
  if [[ "$line" == *operatöriptal* ]]; then
    printf '%s\n' '{"event":"result","result":{"status":"SUCCESS","response":"JW_REVOKE"}}'
    continue
  fi
  if [[ "$line" == *yavaş* ]]; then
    printf '%s\n' '{"event":"step_update","step_update":{"step_type":"tool","state":"ACTIVE","tool_name":"run_command"}}'
    sleep 20
  fi
  printf '%s\n' '{"event":"result","result":{"status":"SUCCESS","response":"Tamamlandı."}}'
"#;

#[test]
fn approval_is_scoped_to_the_chat_and_only_actions_go_to_stock_neon() {
    let f = Fixture::new(false);
    assert_eq!(f.ask("Nasıl yapılır?"), "Bilgi.");
    let prompt = f.ask("Bir klasör oluştur");
    assert!(prompt.contains("Önerilen işlem"));
    assert!(!f.log().contains(ACTION_MODEL));
    assert_eq!(f.ask("Evet, onaylıyorum."), "Tamamlandı.");
    assert_eq!(f.ask("Ne yaptın?"), "Bilgi.");
    assert_eq!(f.ask("İkinci klasörü oluştur"), "Tamamlandı.");
    let log = f.log();
    assert_eq!(log.matches("--agent just-whisper-assistant").count(), 1);
    assert!(log.contains("command(*)"));
    assert!(log.contains("previous_local_result"));
    assert!(log.contains("Bir klasör oluştur"));
    assert!(log.contains("Klasör oluştur."));
    let actions: Vec<_> = log
        .lines()
        .filter(|line| line.contains(ACTION_MODEL))
        .collect();
    assert_eq!(actions.len(), 2);
    for action in actions {
        assert!(!action.contains("--agent"));
        assert!(!action.contains("--effort"));
        assert!(!action.contains("deny"));
    }
    f.assistant.reset();
    assert!(f.ask("Yeni klasör oluştur").contains("Önerilen işlem"));
    assert_eq!(f.log().matches(ACTION_MODEL).count(), 2);
}

#[test]
fn inline_consent_revocation_and_decline() {
    let f = Fixture::new(false);
    assert_eq!(f.ask("Onaylıyorum, klasör oluştur."), "Tamamlandı.");
    assert!(f.ask("İznimi geri alıyorum.").contains("kaldırıldı"));
    assert!(f.ask("Başka klasör oluştur").contains("Önerilen işlem"));
    assert!(f.ask("Hayır.").contains("iptal"));
    assert_eq!(f.ask("Evet"), "Bilgi.");
    assert!(f.ask("Şimdi klasör oluştur").contains("Önerilen işlem"));
    assert_eq!(f.ask("Başka konu"), "Bilgi.");
    assert_eq!(f.ask("Onaylıyorum"), "Bilgi.");
    assert_eq!(f.log().matches(ACTION_MODEL).count(), 1);
}

#[test]
fn consent_requires_an_explicit_user_statement() {
    use consent::parse;
    for text in [
        "Onaylamıyorum",
        "onaylıyorum mu?",
        "“onaylıyorum” yaz",
        "Evet ama yapma",
        "Onaylıyorum dersem ne olur",
        "Buna izin vermiyorum.",
        "Hayır, onaylıyorum deme",
        "Onaylıyorum, ama değişiklik yapma.",
        "Onay veriyorum, deme.",
        "Sadece anlat",
    ] {
        assert!(
            !matches!(parse(text, true), Consent::ApprovePending | Consent::Grant),
            "{text}"
        );
    }
    for text in [
        "ONAYLIYORUM!",
        "Evet.",
        "İzin veriyorum.",
        "Evet, onaylıyorum.",
    ] {
        assert_eq!(parse(text, true), Consent::ApprovePending, "{text}");
    }
    for text in [
        "Onaylıyorum, klasör oluştur.",
        "Klasör oluştur. İzin veriyorum.",
        "Terminali kullanabilirsin, klasör oluştur.",
        "Tüm araçları kullanabilirsin, klasör oluştur.",
    ] {
        assert_eq!(parse(text, false), Consent::Grant, "{text}");
    }
    assert_eq!(parse("Evet", false), Consent::None);
}

#[test]
fn reset_stops_running_action_and_discards_access() {
    let f = Fixture::new(false);
    let g = f.assistant.ask(
        "Onaylıyorum, yavaş klasör oluştur.".into(),
        None,
        "gemini-4-hydrogen",
        "low",
    );
    loop {
        let update = f.rx.recv_timeout(Duration::from_secs(3)).unwrap();
        if matches!(update, AssistantUpdate::Activity { generation, ref text } if generation == g && text.contains("Terminalde"))
        {
            break;
        }
    }
    f.assistant.reset();
    assert!(f.ask("Yeni klasör oluştur").contains("Önerilen işlem"));
    assert_eq!(f.log().matches(ACTION_MODEL).count(), 1);
}

#[test]
#[ignore = "Uses the signed-in AGY account and edits a marker in a temporary directory"]
fn real_neon_inline_and_followup() {
    let f = Fixture::new(true);
    let marker = f.root.join("followup.txt");
    let answer = f.ask(&format!(
        "Onaylıyorum, terminalde printf ile {} dosyasına yalnızca bir yaz.",
        marker.display()
    ));
    eprintln!("{answer}");
    assert_eq!(fs::read_to_string(&marker).unwrap().trim(), "bir");
    let answer = f.ask("Şimdi aynı dosyanın içeriğini iki olarak değiştir.");
    eprintln!("{answer}");
    assert_eq!(fs::read_to_string(&marker).unwrap().trim(), "iki");
}

#[test]
fn web_results_cannot_trigger_an_action_even_with_chat_approval() {
    let f = Fixture::new(false);
    assert!(
        f.ask("Bu sohbet için izin veriyorum.")
            .contains("erişim açık")
    );
    let g = f
        .assistant
        .ask("webden klasör ara".into(), None, "gemini-4-hydrogen", "low");
    loop {
        match f.rx.recv_timeout(Duration::from_secs(3)).unwrap() {
            AssistantUpdate::Error {
                generation,
                message,
            } if generation == g => {
                assert!(message.contains("Arama sonucundan"));
                break;
            }
            AssistantUpdate::Done { .. } => panic!("Unexpected task completion"),
            _ => {}
        }
    }
    assert!(!f.log().contains(ACTION_MODEL));
}

#[test]
fn search_role_only_exposes_web_search() {
    let tools = SEARCH_PROMPT
        .split_once("tools:\n")
        .unwrap()
        .1
        .split_once("---")
        .unwrap()
        .0;
    assert_eq!(tools.trim(), "- search_web");
    assert!(SEARCH_PROMPT.contains("excludeDefaultComponents: true"));
    let settings: Value = serde_json::from_str(SEARCH_SETTINGS).unwrap();
    assert_eq!(
        settings["permissions"]["deny"],
        json!(["command(*)", "write_file(*)", "read_file(*)", "mcp(*)"])
    );
}

#[test]
fn revoking_mid_action_keeps_hydrogen_and_requires_fresh_consent() {
    let f = Fixture::new(false);
    assert_eq!(f.ask("İlk soru"), "Bilgi.");
    f.assistant.ask(
        "Onaylıyorum, yavaş klasör oluştur.".into(),
        None,
        "gemini-4-hydrogen",
        "low",
    );
    loop {
        let event = f.rx.recv_timeout(Duration::from_secs(3)).unwrap();
        if matches!(event, AssistantUpdate::Activity { text, .. } if text.contains("Terminalde")) {
            break;
        }
    }
    assert!(f.ask("Yetkileri geri alıyorum.").contains("kaldırıldı"));
    assert_eq!(f.ask("Ne yaptın?"), "Bilgi.");
    assert!(f.ask("Yeni klasör oluştur").contains("Önerilen işlem"));
    let log = f.log();
    assert!(log.contains("Sonuç doğrulanmadı"));
    assert_eq!(log.matches("--agent just-whisper-assistant").count(), 1);
    assert_eq!(log.matches(ACTION_MODEL).count(), 1);
}

#[test]
fn revoking_with_followup_and_operator_handoff() {
    let f = Fixture::new(false);
    f.ask("Onaylıyorum, klasör oluştur.");
    assert_eq!(f.ask("Yetkilerimi geri alıyorum, ne yaptın?"), "Bilgi.");
    assert!(f.ask("Küçük klasör oluştur").contains("Önerilen işlem"));
    assert!(
        f.ask("Onaylıyorum, operatöriptal klasör")
            .contains("kaldırıldı")
    );
    assert!(f.ask("Yeni klasör oluştur").contains("Önerilen işlem"));
}

#[test]
fn normal_chat_reconnects_with_recent_context_only_until_dismissal() {
    let f = Fixture::new(false);
    f.ask("Hatırlanacak soru");
    f.assistant.children.search.stop();
    f.ask("Sonraki soru");
    assert_eq!(f.log().matches("Hatırlanacak soru").count(), 2);
    f.assistant.reset();
    f.ask("Yeni sohbet");
    assert_eq!(f.log().matches("Hatırlanacak soru").count(), 2);
}

#[test]
fn operator_reports_are_separate_from_the_answer() {
    let mut progress = activity::Progress::default();
    let mut answer = String::new();
    for part in ["JW_", "STATUS Dosya", "yı okuyorum.", "\n"] {
        progress.push(part, &mut answer);
        assert!(answer.is_empty());
    }
    assert_eq!(progress.for_tool("fallback".into()), "Dosyayı okuyorum.");
    assert_eq!(progress.for_tool("fallback".into()), "fallback");
    progress.push("JW_STATUS password=private\nCevap.", &mut answer);
    assert_eq!(progress.for_tool("fallback".into()), "fallback");
    assert_eq!(answer, "Cevap.");
    assert_eq!(
        activity::answer_only("JW_STATUS Bir.\nJW_STATUS İki.\nCevap.\n"),
        "Cevap."
    );
}

#[test]
fn screen_questions_attach_one_screenshot_to_the_chat_prompt() {
    let f = Fixture::new(false);
    assert_eq!(f.ask("Dolar kaç TL?"), "Bilgi.");
    assert!(f.shots.lock().unwrap().is_empty());
    assert_eq!(f.ask_about("Ekranımda ne var?", Some(7)), "Bilgi.");
    assert_eq!(*f.shots.lock().unwrap(), vec![7]);
    let log = f.log();
    let prompts: Vec<_> = log
        .lines()
        .filter(|line| line.contains("session/prompt"))
        .collect();
    assert_eq!(prompts.len(), 2);
    assert!(!prompts[0].contains(r#""type":"image""#));
    let image: Value = serde_json::from_str(prompts[1]).unwrap();
    let blocks = &image["params"]["prompt"];
    assert_eq!(blocks[0]["type"], "image");
    assert_eq!(blocks[0]["mimeType"], "image/png");
    assert_eq!(blocks[0]["data"], "UE5HLURBVEE=");
    assert_eq!(blocks[1]["text"], "Ekranımda ne var?");
    // The chat agent runs over ACP with its restricted settings only.
    assert!(log.contains("--agent just-whisper-assistant --settings"));
    assert!(
        log.contains(r#""configId":"model""#) && log.contains(r#""value":"gemini-4-hydrogen""#)
    );
    // A pending decision never takes a screenshot.
    assert!(f.ask("Bir klasör oluştur").contains("Önerilen işlem"));
    assert!(f.ask_about("Hayır", Some(9)).contains("iptal"));
    assert_eq!(*f.shots.lock().unwrap(), vec![7]);
}

#[test]
fn failed_capture_reports_an_error_without_asking_the_model() {
    let root = std::env::temp_dir().join(format!(
        "just-whisper-capture-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    let path = root.join("mock-agy");
    fs::write(&path, mock_agy(MOCK_ACP, MOCK_OPERATOR)).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    let (tx, rx) = mpsc::channel();
    let assistant = Assistant::spawn_with(
        path,
        root.join("workspace"),
        Arc::new(|_| bail!("Eklenti yok")),
        tx,
    );
    let g = assistant.ask(
        "Ekranımdaki ne?".into(),
        Some(1),
        "gemini-4-hydrogen",
        "low",
    );
    loop {
        match rx.recv_timeout(Duration::from_secs(3)).unwrap() {
            AssistantUpdate::Error {
                generation,
                message,
            } if generation == g => {
                assert!(message.contains("Eklenti yok"), "{message}");
                break;
            }
            AssistantUpdate::Done { .. } => panic!("The model must not answer blind"),
            _ => {}
        }
    }
    assistant.shutdown();
    let log = fs::read_to_string(root.join("workspace/log")).unwrap_or_default();
    assert!(!log.contains("session/prompt"));
    let _ = fs::remove_dir_all(root);
}

#[test]
#[ignore = "Uses the signed-in AGY account and ImageMagick"]
fn real_hydrogen_reads_an_attached_screenshot_and_cites_sources() {
    let root =
        std::env::temp_dir().join(format!("just-whisper-real-screen-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let image = root.join("screen.png");
    let status = std::process::Command::new("magick")
        .args([
            "-size",
            "640x200",
            "xc:white",
            "-fill",
            "black",
            "-pointsize",
            "48",
        ])
        .args(["-annotate", "+30+110", "Hata kodu: KIWI-4217"])
        .arg(&image)
        .status()
        .unwrap();
    assert!(status.success());
    let data = fs::read(&image).unwrap();
    let (tx, rx) = mpsc::channel();
    let assistant = Assistant::spawn_with(
        resolve_agy_binary(),
        root.join("workspace"),
        Arc::new(move |_| {
            Ok(Shot {
                mime: "image/png".into(),
                data: data.clone(),
            })
        }),
        tx,
    );
    let wait = |g: u64| loop {
        match rx.recv_timeout(Duration::from_secs(120)).unwrap() {
            AssistantUpdate::Done {
                generation,
                answer,
                sources,
                ..
            } if generation == g => return (answer, sources),
            AssistantUpdate::Delta { text, .. } => assert!(!text.contains("JW_"), "{text}"),
            AssistantUpdate::Error { message, .. } => panic!("{message}"),
            _ => {}
        }
    };
    let (answer, _) = wait(assistant.ask(
        "Ekranımdaki hata kodu ne? Sadece kodu yaz.".into(),
        Some(1),
        "gemini-4-hydrogen",
        "low",
    ));
    eprintln!("{answer}");
    assert!(answer.contains("KIWI-4217"), "{answer}");
    let (answer, sources) = wait(assistant.ask(
        "Bugün İstanbul'da hava nasıl? Web'de ara.".into(),
        None,
        "gemini-4-hydrogen",
        "low",
    ));
    eprintln!("{answer}\n{sources:?}");
    assert!(!answer.contains("JW_SOURCES"));
    assert!(!sources.is_empty());
    assistant.shutdown();
    let _ = fs::remove_dir_all(root);
}
