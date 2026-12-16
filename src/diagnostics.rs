//! Only pass fixed event names, timings, counts and enum values. In particular,
//! never log server messages, credentials, transcripts or keyboard input.
use std::{
    cell::Cell,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::{OnceLock, mpsc},
    time::SystemTime,
};

const LIMIT: u64 = 1024 * 1024;
static LOG: OnceLock<mpsc::SyncSender<String>> = OnceLock::new();
thread_local! { static TAKE: Cell<u64> = const { Cell::new(0) }; }

pub fn set_take(id: u64) {
    TAKE.set(id);
}

pub fn take() -> u64 {
    TAKE.get()
}

pub fn init() {
    let dir = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| gtk::glib::home_dir().join(".local/state"))
        .join("just-whisper");
    let (tx, rx) = mpsc::sync_channel::<String>(512);
    if LOG.set(tx).is_ok() {
        std::thread::spawn(move || {
            for line in rx {
                if append(&dir, &line).is_err() {
                    eprintln!("Just Whisper tanı günlüğü yazılamadı");
                    break;
                }
            }
        });
    }
}

fn append(dir: &Path, line: &str) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join("just-whisper.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() + line.len() as u64 > LIMIT) {
        fs::rename(&path, dir.join("just-whisper.log.1"))?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    if file.metadata()?.permissions().mode() & 0o777 != 0o600 {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(line.as_bytes())
}

pub fn event(message: std::fmt::Arguments<'_>) {
    if let Some(tx) = LOG.get() {
        let ms = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let _ = tx.try_send(format!(
            "{ms} pid={} take={} {message}\n",
            std::process::id(),
            take()
        ));
    }
}

macro_rules! trace {
    ($($args:tt)*) => { $crate::diagnostics::event(format_args!($($args)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rotates_private_log() {
        let dir = std::env::temp_dir().join(format!("jw-log-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        append(&dir, &"x".repeat(LIMIT as usize)).unwrap();
        append(&dir, "next\n").unwrap();
        let path = dir.join("just-whisper.log");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_to_string(path).unwrap(), "next\n");
        assert_eq!(
            fs::metadata(dir.join("just-whisper.log.1")).unwrap().len(),
            LIMIT
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
