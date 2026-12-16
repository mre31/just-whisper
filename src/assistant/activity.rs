use serde_json::Value;

// AGY uses both CommandLine / AbsolutePath and snake_case keys. Only select
// fields useful to the card. Never display tool output, file contents or stdin.
fn parameter<'a>(info: Option<&'a Value>, keys: &[&str]) -> Option<&'a str> {
    let params = info?.get("parameters")?.as_object()?;
    keys.iter().find_map(|key| {
        params
            .iter()
            .find(|(name, _)| name.replace('_', "").eq_ignore_ascii_case(key))?
            .1
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    })
}

fn sensitive(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "api-key",
        "apikey",
        "authorization",
        "bearer ",
        "private key",
        "cookie",
        "credential",
        "access_key",
        "sshpass",
        "sk-",
        "ghp_",
        "glpat-",
        " -u ",
        " --user ",
        "sudo -s ",
        "://",
    ]
    .iter()
    .any(|word| lower.contains(word))
        || text.contains(['\n', '\r'])
}

fn detail(text: &str) -> String {
    let clean: String = text
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    if clean.chars().count() > 124 {
        let start: String = clean.chars().take(82).collect();
        let end: String = clean.chars().rev().take(38).collect();
        format!("{start}…{}", end.chars().rev().collect::<String>())
    } else {
        clean
    }
}

pub(super) fn format_tool_activity(tool: &str, info: Option<&Value>) -> String {
    let get = |keys: &[&str]| parameter(info, keys);
    let path = || {
        get(&[
            "path",
            "absolutepath",
            "targetfile",
            "filepath",
            "file",
            "directorypath",
            "directory",
            "searchpath",
        ])
    };
    let (label, value) = match tool {
        "search_web" => ("Web’de aranıyor", get(&["query"])),
        "run_command" => (
            "Terminalde çalışıyor",
            get(&["commandline", "command", "cmd"]),
        ),
        "command_status" => ("Komutun sonucu bekleniyor", None),
        "send_command_input" => ("Terminale yanıt gönderiliyor", None),
        "view_file" | "read_file" => ("Dosya okunuyor", path()),
        "list_dir" | "list_directory" => ("Klasör inceleniyor", path()),
        "find_by_name" | "grep_search" | "search_files" => {
            let query = get(&["query", "pattern", "searchterm"]);
            if let (Some(query), Some(path)) = (query, path())
                && !sensitive(query)
                && !sensitive(path)
            {
                return format!("Aranıyor: {}", detail(&format!("{query}  ·  {path}")));
            }
            ("Dosyalarda aranıyor", query.or_else(path))
        }
        "write_to_file" | "write_file" => ("Dosya yazılıyor", path()),
        "edit_file" | "replace_file_content" | "multi_replace_file_content" | "sed_file" => {
            ("Dosya düzenleniyor", path())
        }
        "open_browser_url" | "read_url_content" | "read_browser_page" => {
            let host = get(&["url"])
                .and_then(|url| url.split_once("://"))
                .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
                .and_then(|host| host.rsplit('@').next());
            ("Sayfa inceleniyor", host)
        }
        "call_mcp_tool" => ("Araç çalışıyor", get(&["toolname", "name"])),
        "generate_image" => ("Görsel oluşturuluyor", None),
        "invoke_subagent" => ("Alt ajan çalışıyor", get(&["agentname", "name"])),
        "" => ("İşleniyor", None),
        _ => ("Araç çalışıyor", Some(tool)),
    };
    if value.is_some_and(sensitive) && tool == "run_command" {
        return "Komutu çalıştırıyorum.".into();
    }
    match value.filter(|text| !sensitive(text)) {
        Some(value) => format!("{label}: {}", detail(value)),
        None => format!("{label}…"),
    }
}

const STATUS: &str = "JW_STATUS ";

/// AGY includes pre-tool text in both streamed deltas and the final response.
/// Keep progress out of the answer, clipboard, sources and chat history.
pub(super) fn answer_only(raw: &str) -> String {
    raw.lines()
        .filter(|line| !line.trim_start().starts_with(STATUS))
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Default)]
pub(super) struct Progress {
    line: String,
    report: Option<String>,
}

impl Progress {
    // Buffer only possible status lines, including a prefix split across deltas.
    pub fn push(&mut self, delta: &str, answer: &mut String) {
        for part in delta.split_inclusive('\n') {
            self.line.push_str(part);
            let text = self.line.trim_start();
            if text.starts_with(STATUS) || STATUS.starts_with(text) {
                if self.line.ends_with('\n') {
                    self.flush(answer);
                }
            } else {
                answer.push_str(&self.line);
                self.line.clear();
            }
        }
    }

    pub fn flush(&mut self, answer: &mut String) {
        if let Some(report) = self.line.trim_start().strip_prefix(STATUS) {
            let text = report.trim();
            if !text.is_empty() && !sensitive(text) && !text.contains(['`', '/', '\\']) {
                self.report = Some(detail(text));
            }
        } else {
            answer.push_str(&self.line);
        }
        self.line.clear();
    }

    pub fn for_tool(&mut self, fallback: String) -> String {
        self.report.take().unwrap_or(fallback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn activity(tool: &str, params: Value) -> String {
        format_tool_activity(tool, Some(&json!({"parameters": params})))
    }

    #[test]
    fn describes_commands_files_and_queries() {
        assert_eq!(
            activity("run_command", json!({"CommandLine":"ls -la /tmp"})),
            "Terminalde çalışıyor: ls -la /tmp"
        );
        assert_eq!(
            activity("read_file", json!({"Path":"/tmp/sample.txt"})),
            "Dosya okunuyor: /tmp/sample.txt"
        );
        assert_eq!(
            activity(
                "replace_file_content",
                json!({"TargetFile":"/a", "ReplacementContent":"x"})
            ),
            "Dosya düzenleniyor: /a"
        );
        assert_eq!(
            activity(
                "grep_search",
                json!({"query":"timeout", "search_path":"/src"})
            ),
            "Aranıyor: timeout  ·  /src"
        );
        assert_eq!(
            activity(
                "read_url_content",
                json!({"URL":"https://user:passwd@example.org/foo?key=x"})
            ),
            "Sayfa inceleniyor: example.org"
        );
        assert!(
            activity("run_command", json!({"command_line": "ş".repeat(400)}))
                .chars()
                .count()
                < 150
        );
    }

    #[test]
    fn protects_sensitive_tool_arguments() {
        for command in [
            "curl -H 'Authorization: Bearer PRIVATE'",
            "echo PRIVATE\nls",
            "tool --token PRIVATE",
        ] {
            assert!(!activity("run_command", json!({"CommandLine":command})).contains("PRIVATE"));
        }
        assert!(!activity("send_command_input", json!({"Input":"PRIVATE"})).contains("PRIVATE"));
    }
}
