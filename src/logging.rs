use chrono::{DateTime, Local, NaiveDate, SecondsFormat, Utc};
use flate2::{Compression, write::GzEncoder};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const ACTIVE: &str = "moondash.log";
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(30);

pub struct Change {
    pub label: String,
    before: Option<String>,
    after: String,
}

impl Change {
    pub fn new(label: impl Into<String>, before: Option<String>, after: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            before,
            after: after.into(),
        }
    }

    pub fn number(
        label: impl Into<String>,
        before: Option<f64>,
        after: f64,
        precision: usize,
        unit: &str,
    ) -> Self {
        let format = |value: f64| format!("{value:.precision$}{unit}");
        Self::new(label, before.map(format), format(after))
    }

    fn message(&self) -> Option<String> {
        let before = self.before.as_deref().unwrap_or("unknown");
        (self.before.as_deref() != Some(self.after.as_str()))
            .then(|| format!("{}: {before} -> {}", self.label, self.after))
    }

    pub fn record(&self) {
        if let Some(message) = self.message() {
            log::info!(target: "moondash::settings", "{message}");
        }
    }
}

enum Command {
    Entry(LogEntry),
    Flush(Sender<()>),
    Stop,
}

struct LogEntry {
    file_line: String,
    console_timestamp: String,
    target: String,
    message: String,
    level: log::Level,
}

struct Logger(Sender<Command>);

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        (metadata.target() == "moondash" || metadata.target().starts_with("moondash::"))
            && metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let entry = format_log_entry(record);
        if let Err(error) = self.0.send(Command::Entry(entry))
            && let Command::Entry(entry) = error.0
        {
            let _ = writeln!(
                io::stdout(),
                "{}",
                console_line(&entry, console_colors_enabled())
            );
        }
    }

    fn flush(&self) {
        let (ack, flushed) = mpsc::channel();
        if self.0.send(Command::Flush(ack)).is_ok() {
            let _ = flushed.recv_timeout(Duration::from_secs(2));
        }
    }
}

fn format_log_entry(record: &log::Record<'_>) -> LogEntry {
    let now = Local::now();
    let message = escape_message(&record.args().to_string());
    let file_line = persisted_line(
        now.to_rfc3339_opts(SecondsFormat::Millis, false),
        record.level(),
        std::process::id(),
        record.target(),
        &message,
    );
    LogEntry {
        file_line,
        console_timestamp: now
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Millis, true),
        target: record.target().to_owned(),
        message,
        level: record.level(),
    }
}

fn persisted_line(
    timestamp: String,
    level: log::Level,
    pid: u32,
    target: &str,
    message: &str,
) -> String {
    format!(
        "{timestamp} {:<5} pid={pid} [{}] {message}",
        level,
        target.trim_start_matches("moondash::"),
    )
}

fn escape_message(message: &str) -> String {
    use std::fmt::Write as _;

    let mut escaped = String::new();
    for ch in message.chars() {
        if ch.is_control() {
            let _ = write!(escaped, "{}", ch.escape_default());
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

fn color_enabled(no_color: bool, setting: Option<&str>) -> bool {
    !no_color && !matches!(setting, Some("0" | "never"))
}

fn console_colors_enabled() -> bool {
    color_enabled(
        std::env::var_os("NO_COLOR").is_some(),
        std::env::var("MOONDASH_LOG_COLOR").ok().as_deref(),
    )
}

fn console_line(entry: &LogEntry, color: bool) -> String {
    let (label, message, color_code) = console_presentation(entry);
    let source = console_source(&entry.target);
    let prefix = format!("{} {label} [{source}]", entry.console_timestamp);
    if color {
        let prefix = format!("\x1b[90m{prefix}\x1b[0m ");
        match color_code {
            Some(color_code) => format!("{prefix}\x1b[{color_code}m{message}\x1b[0m"),
            None => format!("{prefix}{message}"),
        }
    } else {
        format!("{prefix} {message}")
    }
}

fn console_presentation(entry: &LogEntry) -> (&'static str, &str, Option<&'static str>) {
    let default_label = match entry.level {
        log::Level::Error => "[ERRO]",
        log::Level::Warn => "[WARN]",
        log::Level::Info => "[INFO]",
        log::Level::Debug => "[DEBG]",
        log::Level::Trace => "[TRCE]",
    };

    if entry.target == "moondash::notifications" {
        match entry.level {
            log::Level::Info if let Some(message) = entry.message.strip_prefix("[success] ") => {
                return ("[SUCC]", message, Some("32"));
            }
            log::Level::Info if let Some(message) = entry.message.strip_prefix("[info] ") => {
                return ("[INFO]", message, Some("36"));
            }
            log::Level::Info if let Some(message) = entry.message.strip_prefix("dismissed ") => {
                return ("[DISM]", strip_notification_severity(message), Some("35"));
            }
            log::Level::Warn if let Some(message) = entry.message.strip_prefix("[warning] ") => {
                return ("[WARN]", message, Some("33"));
            }
            log::Level::Error if let Some(message) = entry.message.strip_prefix("[error] ") => {
                return ("[ERRO]", message, Some("31"));
            }
            _ => {}
        }
    }

    let color = match entry.level {
        log::Level::Error => Some("31"),
        log::Level::Warn => Some("33"),
        log::Level::Info => None,
        log::Level::Debug | log::Level::Trace => Some("90"),
    };
    (default_label, &entry.message, color)
}

fn strip_notification_severity(message: &str) -> &str {
    ["[error] ", "[warning] ", "[success] ", "[info] "]
        .iter()
        .find_map(|severity| message.strip_prefix(severity))
        .unwrap_or(message)
}

fn console_source(target: &str) -> String {
    let source = target
        .strip_prefix("moondash::")
        .unwrap_or(target)
        .split("::")
        .next()
        .unwrap_or("main");
    let mut tag = source.chars().take(4).collect::<String>().to_uppercase();
    while tag.len() < 4 {
        tag.push(' ');
    }
    tag
}

pub struct Guard {
    sender: Sender<Command>,
    writer: Option<JoinHandle<()>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.sender.send(Command::Stop);
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

pub fn init() -> Option<Guard> {
    let home = std::env::var_os("HOME").filter(|value| !value.is_empty());
    let directory = home.map(|home| PathBuf::from(home).join("printer_data/logs"));
    let (sender, receiver) = mpsc::channel();
    let writer = thread::Builder::new()
        .name("moondash-log".into())
        .spawn(move || write_logs(directory.as_deref(), receiver))
        .map_err(|error| eprintln!("moondash: could not start log writer: {error}"))
        .ok()?;
    let guard = Guard {
        sender,
        writer: Some(writer),
    };
    if log::set_boxed_logger(Box::new(Logger(guard.sender.clone()))).is_err() {
        eprintln!("moondash: could not register log writer");
        return None;
    }
    log::set_max_level(log::LevelFilter::Info);
    Some(guard)
}

fn write_logs(directory: Option<&Path>, receiver: Receiver<Command>) {
    let mut console = io::stdout();
    let color = console_colors_enabled();
    if directory.is_none() {
        let _ = writeln!(console, "moondash: HOME is unset, writing logs to stderr");
    }
    let mut last_maintenance = None::<Instant>;
    let mut last_error = None::<String>;
    loop {
        let entry = match receiver.recv_timeout(MAINTENANCE_INTERVAL) {
            Ok(Command::Entry(entry)) => Some(entry),
            Ok(Command::Flush(ack)) => {
                let _ = ack.send(());
                continue;
            }
            Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => None,
        };
        let maintenance =
            last_maintenance.is_none_or(|last| last.elapsed() >= MAINTENANCE_INTERVAL);
        if maintenance {
            last_maintenance = Some(Instant::now());
        }
        if let Some(directory) = directory {
            match write_log(
                directory,
                Local::now().date_naive(),
                entry.as_ref().map(|entry| entry.file_line.as_str()),
                maintenance,
            ) {
                Ok(()) => {
                    if maintenance {
                        last_error = None;
                    }
                }
                Err(error) => {
                    let error = error.to_string();
                    if last_error.as_ref() != Some(&error) {
                        let _ = writeln!(
                            console,
                            "moondash: log error in {}: {error}",
                            directory.display()
                        );
                        last_error = Some(error);
                    }
                }
            }
        }
        if let Some(entry) = entry {
            let _ = writeln!(console, "{}", console_line(&entry, color));
        }
    }
}

fn write_log(
    directory: &Path,
    today: NaiveDate,
    line: Option<&str>,
    maintenance: bool,
) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(directory.join(".moondash.log.lock"))?;
    lock.lock()?;

    let active = directory.join(ACTIVE);
    let mut rotated = false;
    if let Ok(metadata) = fs::metadata(&active) {
        let date = DateTime::<Local>::from(metadata.modified()?).date_naive();
        if metadata.len() > 0 && date != today {
            fs::rename(&active, next_archive_name(directory, date))?;
            rotated = true;
        }
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(active)?;
    if let Some(line) = line {
        // One write buffer keeps each entry together even across separate instances.
        file.write_all(format!("{line}\n").as_bytes())?;
    }
    if rotated || maintenance {
        archive_pending(directory)?;
    }
    Ok(())
}

fn next_archive_name(directory: &Path, date: NaiveDate) -> PathBuf {
    for sequence in 0.. {
        let suffix = if sequence == 0 {
            String::new()
        } else {
            format!("-{sequence}")
        };
        let path = directory.join(format!("moondash-{date}{suffix}.log"));
        if !path.exists() && !path.with_extension("tar.gz").exists() {
            return path;
        }
    }
    unreachable!()
}

fn archive_pending(directory: &Path) -> io::Result<()> {
    let mut result = Ok(());
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(stamp) = name
            .to_str()
            .and_then(|name| name.strip_prefix("moondash-"))
            .and_then(|name| name.strip_suffix(".log"))
        else {
            continue;
        };
        let Some(date) = stamp.get(..10) else {
            continue;
        };
        let suffix = &stamp[10..];
        if NaiveDate::parse_from_str(date, "%Y-%m-%d").is_err()
            || (!suffix.is_empty()
                && !suffix.strip_prefix('-').is_some_and(|digits| {
                    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
                }))
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        if let Err(error) = archive_file(directory, &entry.path(), Path::new(&name)) {
            result = Err(error);
        }
    }
    result
}

fn archive_file(directory: &Path, source: &Path, name: &Path) -> io::Result<()> {
    let archive = source.with_extension("tar.gz");
    if !archive.exists() {
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        let encoder = GzEncoder::new(temp.as_file_mut(), Compression::default());
        let mut tar = tar::Builder::new(encoder);
        tar.append_file(name, &mut File::open(source)?)?;
        tar.into_inner()?.finish()?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&archive)
            .map_err(|error| error.error)?;
    }
    File::open(directory)?.sync_all()?;
    fs::remove_file(source)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::GzDecoder;
    use std::{fs::FileTimes, io::Read, time::SystemTime};

    #[test]
    fn formats_setting_transitions_and_skips_unchanged_values() {
        assert_eq!(
            Change::number("Flow", Some(100.), 105., 0, "%")
                .message()
                .as_deref(),
            Some("Flow: 100% -> 105%")
        );
        assert_eq!(
            Change::number("Flow", Some(100.), 100., 0, "%").message(),
            None
        );
    }

    #[test]
    fn enables_captured_console_color_by_default_and_respects_opt_outs() {
        assert!(color_enabled(false, None));
        assert!(color_enabled(false, Some("1")));
        assert!(!color_enabled(true, Some("1")));
        assert!(!color_enabled(false, Some("0")));
        assert!(!color_enabled(false, Some("never")));
    }

    #[test]
    fn formats_console_prefix_and_severity_palette() {
        let message = escape_message("printer\n\x1b[31m");
        assert_eq!(message, "printer\\n\\u{1b}[31m");
        let warning = console_entry(log::Level::Warn, "moondash::ui", &message);
        assert_eq!(
            console_line(&warning, false),
            "2026-12-16T13:48:00.123Z [WARN] [UI  ] printer\\n\\u{1b}[31m"
        );
        assert_eq!(
            console_line(&warning, true),
            "\x1b[90m2026-12-16T13:48:00.123Z [WARN] [UI  ]\x1b[0m \x1b[33mprinter\\n\\u{1b}[31m\x1b[0m"
        );
        assert!(
            console_line(
                &console_entry(log::Level::Error, "moondash", "failed"),
                true
            )
            .ends_with("\x1b[31mfailed\x1b[0m")
        );
        assert_eq!(
            console_line(&console_entry(log::Level::Info, "moondash", "ready"), true),
            "\x1b[90m2026-12-16T13:48:00.123Z [INFO] [MOON]\x1b[0m ready"
        );
        for (level, message, plain, color_code) in [
            (
                log::Level::Info,
                "[success] Klipper: Print complete",
                "2026-12-16T13:48:00.123Z [SUCC] [NOTI] Klipper: Print complete",
                "32",
            ),
            (
                log::Level::Info,
                "[info] Moonraker: Connecting",
                "2026-12-16T13:48:00.123Z [INFO] [NOTI] Moonraker: Connecting",
                "36",
            ),
            (
                log::Level::Info,
                "dismissed [error] dev_notification_sample: Lane failed",
                "2026-12-16T13:48:00.123Z [DISM] [NOTI] dev_notification_sample: Lane failed",
                "35",
            ),
            (
                log::Level::Info,
                "dismissed [warning] dev_notification_camera: Camera offline",
                "2026-12-16T13:48:00.123Z [DISM] [NOTI] dev_notification_camera: Camera offline",
                "35",
            ),
            (
                log::Level::Info,
                "dismissed [success] dev_notification_ready: Print complete",
                "2026-12-16T13:48:00.123Z [DISM] [NOTI] dev_notification_ready: Print complete",
                "35",
            ),
            (
                log::Level::Info,
                "dismissed [info] dev_notification_update: Update available",
                "2026-12-16T13:48:00.123Z [DISM] [NOTI] dev_notification_update: Update available",
                "35",
            ),
            (
                log::Level::Warn,
                "[warning] Moonraker: disconnected",
                "2026-12-16T13:48:00.123Z [WARN] [NOTI] Moonraker: disconnected",
                "33",
            ),
            (
                log::Level::Error,
                "[error] Klipper: failed",
                "2026-12-16T13:48:00.123Z [ERRO] [NOTI] Klipper: failed",
                "31",
            ),
        ] {
            let entry = console_entry(level, "moondash::notifications", message);
            assert_eq!(console_line(&entry, false), plain);
            let (prefix, body) = plain.split_once(" [NOTI] ").unwrap();
            assert_eq!(
                console_line(&entry, true),
                format!("\x1b[90m{prefix} [NOTI]\x1b[0m \x1b[{color_code}m{body}\x1b[0m")
            );
        }

        let unrelated = console_entry(
            log::Level::Info,
            "moondash::ui",
            "[info] Moonraker: Connecting",
        );
        assert_eq!(
            console_line(&unrelated, true),
            "\x1b[90m2026-12-16T13:48:00.123Z [INFO] [UI  ]\x1b[0m [info] Moonraker: Connecting"
        );

        let mismatched = console_entry(
            log::Level::Info,
            "moondash::notifications",
            "[warning] Moonraker: disconnected",
        );
        assert_eq!(
            console_line(&mismatched, false),
            "2026-12-16T13:48:00.123Z [INFO] [NOTI] [warning] Moonraker: disconnected"
        );
    }

    #[test]
    fn persisted_lines_keep_the_existing_local_timestamp_pid_target_and_escaping() {
        assert_eq!(
            persisted_line(
                "2026-12-16T13:48:00.123+00:00".to_owned(),
                log::Level::Info,
                1234,
                "moondash::notifications",
                "printer\\n",
            ),
            "2026-12-16T13:48:00.123+00:00 INFO  pid=1234 [notifications] printer\\n"
        );
    }

    fn console_entry(level: log::Level, target: &str, message: &str) -> LogEntry {
        LogEntry {
            file_line: String::new(),
            console_timestamp: "2026-12-16T13:48:00.123Z".to_owned(),
            target: target.to_owned(),
            message: message.to_owned(),
            level,
        }
    }

    #[test]
    fn rolls_the_previous_day_and_recovers_uncompressed_logs() {
        let directory = tempfile::tempdir().unwrap();
        let directory = directory.path();
        let active = directory.join(ACTIVE);
        let now = Local::now();
        let yesterday = now.date_naive().pred_opt().unwrap();
        let previous_time = SystemTime::now() - Duration::from_secs(24 * 60 * 60 + 3600);
        let previous_date = DateTime::<Local>::from(previous_time).date_naive();
        fs::write(&active, "previous entry\n").unwrap();
        File::options()
            .write(true)
            .open(&active)
            .unwrap()
            .set_times(FileTimes::new().set_modified(previous_time))
            .unwrap();

        let recovered = format!("moondash-{}-1", yesterday.pred_opt().unwrap());
        fs::write(
            directory.join(format!("{recovered}.log")),
            "recovered entry\n",
        )
        .unwrap();
        write_log(directory, now.date_naive(), None, true).unwrap();
        assert_eq!(fs::read_to_string(&active).unwrap(), "");
        write_log(directory, now.date_naive(), Some("current entry"), false).unwrap();

        assert_eq!(fs::read_to_string(active).unwrap(), "current entry\n");
        for (stem, expected) in [
            (format!("moondash-{previous_date}"), "previous entry\n"),
            (recovered, "recovered entry\n"),
        ] {
            let log_name = format!("{stem}.log");
            let compressed = File::open(directory.join(format!("{stem}.tar.gz"))).unwrap();
            let mut archive = tar::Archive::new(GzDecoder::new(compressed));
            let mut entries = archive.entries().unwrap();
            let mut entry = entries.next().unwrap().unwrap();
            assert_eq!(entry.path().unwrap(), Path::new(&log_name));
            let mut contents = String::new();
            entry.read_to_string(&mut contents).unwrap();
            assert_eq!(contents, expected);
            assert!(entries.next().is_none());
            assert!(!directory.join(log_name).exists());
        }
    }
}
