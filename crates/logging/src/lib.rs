//! Shared file logging for every AI SSH process.
//!
//! Logs go to `<AISSH_ROOT>/logs/aissh-<component>-YYYY-MM-DD.log`, one file
//! per component per day, owner-only like the rest of the configuration tree.
//! Separate files per component avoid Windows sharing conflicts when the
//! desktop app and daemon are alive at the same time. The default filter is
//! `info` so warnings and errors are always recorded; `RUST_LOG` still
//! overrides it when a more detailed trace is needed.

use aissh_config::{Paths, permissions};
use chrono::{Duration, Local, NaiveDate};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{EnvFilter, Layer, prelude::*};

/// How many days of log files are kept. Logging retention is deliberately
/// independent of `retention_days`, which governs session recordings.
pub const LOG_RETENTION_DAYS: i64 = 14;

/// The largest value accepted for one frontend log field, in bytes.
pub const MAX_FRONTEND_FIELD_BYTES: usize = 16 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum LoggingError {
    #[error("log I/O error: {0}")]
    Io(#[from] io::Error),
}

/// The longest error text kept in a log field, in bytes, including the
/// truncation marker when the text had to be cut.
pub const MAX_ERROR_TEXT_BYTES: usize = 512;

/// Appended when [`sanitize_error_text`] shortens a message; its length counts
/// against [`MAX_ERROR_TEXT_BYTES`].
const TRUNCATION_SUFFIX: &str = "… (truncated)";

/// Prepares a free-form error message for a log line.
///
/// Credentials are masked like [`redact_text`], URL query strings and fragments
/// are removed because they can carry signed tokens (a release asset URL with a
/// signature, for example), and the result is capped at
/// [`MAX_ERROR_TEXT_BYTES`] so one dependency error cannot flood the file.
pub fn sanitize_error_text(value: &str) -> String {
    let redacted = redact_text(value);
    let without_queries = strip_url_queries(&redacted);
    if without_queries.len() <= MAX_ERROR_TEXT_BYTES {
        return without_queries;
    }
    let budget = MAX_ERROR_TEXT_BYTES.saturating_sub(TRUNCATION_SUFFIX.len());
    let mut end = budget.min(without_queries.len());
    while !without_queries.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{TRUNCATION_SUFFIX}", &without_queries[..end])
}

/// Removes `?query` and `#fragment` from every URL in `value`, keeping the
/// scheme, host and path.
fn strip_url_queries(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(index) = rest.find("://") {
        out.push_str(&rest[..index + 3]);
        let after = &rest[index + 3..];
        let end = after
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, '"' | '\'' | '(' | ')' | '<' | '>' | '`' | ']' | '}')
            })
            .unwrap_or(after.len());
        let url = &after[..end];
        let cut = url.find(['?', '#']).unwrap_or(url.len());
        out.push_str(&url[..cut]);
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// Error codes that describe a client-side condition rather than a fault of the
/// daemon or the remote host: a busy, missing or closed session, a rejected
/// argument, an addressed path that is missing or forbidden, or a capability
/// the remote server does not have. They are still recorded, but as warnings,
/// so real failures stand out in the log.
pub fn is_client_error(code: &str) -> bool {
    matches!(
        code,
        "SESSION_BUSY"
            | "SESSION_NOT_FOUND"
            | "SESSION_CLOSED"
            | "SESSION_DISCONNECTED"
            | "TARGET_NOT_FOUND"
            | "COMMAND_NOT_FOUND"
            | "COMMAND_NOT_RUNNING"
            | "PTY_NOT_OPEN"
            | "FILE_EXISTS"
            | "FILE_NOT_FOUND"
            | "PERMISSION_DENIED"
            | "INTERACTIVE_REQUIRED"
            | "INVALID_ARGUMENT"
            | "SFTP_UNAVAILABLE"
    )
}

/// Holds the non-blocking writer's worker thread alive for the process lifetime.
#[must_use = "dropping the guard stops the background log writer"]
pub struct LoggingGuard {
    _writer: WorkerGuard,
}

/// Initializes logging for a top-level process.
///
/// `echo_stderr` keeps the console output CLI users and headless deployments
/// rely on. `aissh-mcp` passes `false` because its stderr is owned by the MCP
/// client. Returns `None` when the log file cannot be opened; the process keeps
/// running rather than refusing to start because of the logger.
pub fn init(component: &str, echo_stderr: bool, retention_days: i64) -> Option<LoggingGuard> {
    let Some(paths) = discover_paths() else {
        install_stderr_fallback();
        install_panic_hook();
        return None;
    };
    let _ = fs::create_dir_all(&paths.logs);
    let _ = permissions::restrict(&paths.logs, 0o700);
    match build_logger(&paths.logs, component, echo_stderr) {
        Ok(guard) => {
            cleanup_logs(&paths.logs, retention_days);
            install_panic_hook();
            Some(LoggingGuard { _writer: guard })
        }
        Err(error) => {
            eprintln!(
                "aissh logging: cannot open {}: {error}; continuing with stderr only",
                paths.logs.display()
            );
            install_stderr_fallback();
            install_panic_hook();
            None
        }
    }
}

/// Installs a stderr-only subscriber when the log file cannot be opened, so
/// tracing events are still visible instead of being dropped.
fn install_stderr_fallback() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(default_filter())
        .with_ansi(false)
        .with_target(true)
        .with_thread_ids(true)
        .with_writer(io::stderr)
        .try_init();
}

/// Initializes the `aissh-mcp` logger. The adapter is spawned by an MCP client
/// that reads its own stdout and keeps stderr on a pipe, so it writes only to
/// the file.
pub fn init_mcp(retention_days: i64) -> Option<LoggingGuard> {
    init("aissh-mcp", false, retention_days)
}

fn discover_paths() -> Option<Paths> {
    match Paths::discover() {
        Ok(paths) => Some(paths),
        Err(error) => {
            eprintln!("aissh logging: cannot resolve configuration root: {error}");
            None
        }
    }
}

fn build_logger(
    dir: &Path,
    component: &str,
    echo_stderr: bool,
) -> Result<WorkerGuard, LoggingError> {
    let filter = default_filter();
    let (file_writer, guard) = tracing_appender::non_blocking(open_daily(dir, component)?);
    let file_layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_target(true)
        .with_thread_ids(true)
        .with_writer(file_writer)
        .with_filter(filter.clone());
    let stderr_layer = echo_stderr.then(|| {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_target(true)
            .with_thread_ids(true)
            .with_writer(io::stderr)
            .with_filter(filter)
    });
    tracing_subscriber::registry()
        .with(file_layer)
        .with(stderr_layer)
        .init();
    Ok(guard)
}

/// The filter in effect: `RUST_LOG` when set and valid, otherwise `info`.
pub fn default_filter() -> EnvFilter {
    match std::env::var("RUST_LOG") {
        Ok(value) if !value.trim().is_empty() => {
            EnvFilter::try_new(&value).unwrap_or_else(|_| EnvFilter::new("info"))
        }
        _ => EnvFilter::new("info"),
    }
}

fn open_daily(dir: &Path, component: &str) -> io::Result<DailyFileWriter> {
    Ok(DailyFileWriter {
        dir: dir.to_path_buf(),
        component: component.to_owned(),
        current: None,
    })
}

/// Appends to `aissh-<component>-YYYY-MM-DD.log`, switching files when the
/// local date changes.
struct DailyFileWriter {
    dir: PathBuf,
    component: String,
    current: Option<(NaiveDate, fs::File)>,
}

impl DailyFileWriter {
    fn file_for(&mut self, date: NaiveDate) -> io::Result<&mut fs::File> {
        let needs_new = match &self.current {
            Some((current, _)) => *current != date,
            None => true,
        };
        if needs_new {
            let path = self.dir.join(format!(
                "aissh-{}-{}.log",
                self.component,
                date.format("%Y-%m-%d")
            ));
            let file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            let _ = permissions::restrict(&path, 0o600);
            self.current = Some((date, file));
        }
        Ok(&mut self.current.as_mut().expect("just initialized").1)
    }
}

impl Write for DailyFileWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let file = self.file_for(Local::now().date_naive())?;
        file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.current {
            Some((_, file)) => file.flush(),
            None => Ok(()),
        }
    }
}

fn cleanup_logs(dir: &Path, retention_days: i64) {
    if let Err(error) = cleanup_old_logs(dir, retention_days) {
        tracing::warn!(%error, dir = %dir.display(), "cannot clean old logs");
    }
}

/// Removes `aissh-*.log` files older than `retention_days`. Only files this
/// module named are touched, so unrelated files in the directory are left
/// alone.
pub fn cleanup_old_logs(dir: &Path, retention_days: i64) -> io::Result<()> {
    let cutoff = Local::now().date_naive() - Duration::days(retention_days.max(1));
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let Some(date) = log_file_date(&path) else {
            continue;
        };
        if date < cutoff {
            if let Err(error) = fs::remove_file(&path) {
                tracing::warn!(%error, file = %path.display(), "cannot remove old log file");
            }
        }
    }
    Ok(())
}

fn log_file_date(path: &Path) -> Option<NaiveDate> {
    let name = path.file_stem()?.to_str()?;
    let rest = name.strip_prefix("aissh-")?;
    // `aissh-<component>-YYYY-MM-DD`: the trailing date is the last 10 bytes
    // before a separating hyphen, so components such as `aissh-mcp` keep their
    // own hyphens.
    if rest.len() < 12 {
        return None;
    }
    let (component, date) = rest.split_at(rest.len() - 11);
    if component.is_empty() {
        return None;
    }
    let date = date.strip_prefix('-')?;
    NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()
}

/// Reports a panic through the active logger and then forwards to the previous
/// hook, so the console or dialog behavior is unchanged.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|location| {
                format!(
                    "{}:{}:{}",
                    location.file(),
                    location.line(),
                    location.column()
                )
            })
            .unwrap_or_else(|| "unknown".into());
        let message = panic_message(info.payload());
        tracing::error!(panic = true, %location, %message, "process panicked");
        previous(info);
    }));
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".into()
    }
}

/// Truncates a frontend-supplied field on a UTF-8 boundary.
pub fn truncate_field(value: &str) -> String {
    let value = redact_text(value);
    if value.len() <= MAX_FRONTEND_FIELD_BYTES {
        return value;
    }
    let mut end = MAX_FRONTEND_FIELD_BYTES;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… (truncated)", &value[..end])
}

/// Masks common credential shapes in free-form error text.
///
/// Structured fields are redacted by key in [`redact_json`]; this covers the
/// other path where a credential can appear: a formatted error message from a
/// dependency or a remote host (`password=...`, `Bearer ...`, or a URL with
/// userinfo). It is pattern-based, so unusual formats in arbitrary third-party
/// text may still slip through.
pub fn redact_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(index) = find_next_credential(rest) {
        out.push_str(&rest[..index.start]);
        out.push_str("[redacted]");
        rest = &rest[index.end..];
    }
    out.push_str(rest);
    out
}

struct Match {
    start: usize,
    end: usize,
}

/// Finds the next credential-looking span: a `key=value` pair for a sensitive
/// key, a `Bearer` token, or URL userinfo. The value itself is replaced while
/// the key stays visible for diagnosis.
fn find_next_credential(value: &str) -> Option<Match> {
    let lower = value.to_ascii_lowercase();
    let mut best: Option<Match> = None;

    // `password=...`, `token: ...`, `api_key = ...` down to the next whitespace
    // or delimiter.
    for key in [
        "password",
        "passphrase",
        "secret",
        "token",
        "authorization",
        "api_key",
        "apikey",
        "private_key",
        "privatekey",
    ] {
        let mut from = 0;
        while let Some(position) = lower[from..].find(key) {
            let start = from + position;
            let after_key = start + key.len();
            let rest = &value[after_key..];
            let trimmed = rest.trim_start();
            let ws = rest.len() - trimmed.len();
            if let Some(separator) = trimmed.chars().next()
                && matches!(separator, '=' | ':')
            {
                let after_separator = &trimmed[separator.len_utf8()..];
                let value_trimmed = after_separator.trim_start();
                let value_start = after_key + ws + separator.len_utf8() + after_separator.len()
                    - value_trimmed.len();
                let (value_start, value_end) = match value_trimmed.chars().next() {
                    Some(quote @ ('"' | '\'')) => {
                        let start = value_start + quote.len_utf8();
                        let end = start + value[start..].find(quote).unwrap_or(value.len() - start);
                        (start, end)
                    }
                    _ => {
                        let end = value_start
                            + value[value_start..]
                                .find(|c: char| {
                                    c.is_whitespace()
                                        || matches!(
                                            c,
                                            ',' | ';' | '&' | '"' | '\'' | ')' | ']' | '}'
                                        )
                                })
                                .unwrap_or(value.len() - value_start);
                        (value_start, end)
                    }
                };
                if value_end > value_start {
                    best = Some(match best {
                        Some(current) if current.start <= start => current,
                        _ => Match {
                            start: value_start,
                            end: value_end,
                        },
                    });
                }
            }
            from = after_key;
        }
    }

    // `Bearer <token>`.
    if let Some(position) = lower.find("bearer ") {
        let start = position + "bearer ".len();
        let end = start
            + value[start..]
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ','))
                .unwrap_or(value.len() - start);
        if end > start && best.as_ref().is_none_or(|current| start < current.start) {
            best = Some(Match { start, end });
        }
    }

    // URL userinfo: `scheme://user:pass@host`.
    if let Some(position) = lower.find("://") {
        let authority_start = position + 3;
        if let Some(at_offset) = value[authority_start..].find('@') {
            let at = authority_start + at_offset;
            if !value[authority_start..at].contains('/') {
                if best
                    .as_ref()
                    .is_none_or(|current| authority_start < current.start)
                {
                    best = Some(Match {
                        start: authority_start,
                        end: at,
                    });
                }
            }
        }
    }

    best
}

/// Replaces values of keys that look like credentials in a JSON context value.
/// Key names are matched case-insensitively, so `password`, `passphrase`,
/// `token`, `secret`, `authorization`, `privateKey` and `apiKey` are covered.
pub fn redact_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut redacted = serde_json::Map::with_capacity(map.len());
            for (key, item) in map {
                if is_sensitive_key(key) {
                    redacted.insert(key.clone(), serde_json::Value::String("[redacted]".into()));
                } else {
                    redacted.insert(key.clone(), redact_json(item));
                }
            }
            serde_json::Value::Object(redacted)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(redact_json).collect())
        }
        other => other.clone(),
    }
}

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    [
        "password",
        "passphrase",
        "secret",
        "token",
        "authorization",
        "privatekey",
        "private_key",
        "apikey",
        "api_key",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aissh-logging-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn log_file_date_parses_only_our_daily_files() {
        let date = log_file_date(Path::new("aissh-aisshd-2026-12-25.log"));
        assert_eq!(date.unwrap().to_string(), "2026-12-25");
        let date = log_file_date(Path::new("aissh-aissh-mcp-2026-12-25.log"));
        assert_eq!(date.unwrap().to_string(), "2026-12-25");
        assert!(log_file_date(Path::new("aissh.log")).is_none());
        assert!(log_file_date(Path::new("aissh-latest.log")).is_none());
        assert!(log_file_date(Path::new("aissh-2026-12-25.log")).is_none());
        assert!(log_file_date(Path::new("other-2026-12-25.log")).is_none());
    }

    #[test]
    fn cleanup_removes_only_expired_daily_logs() {
        let dir = temp_dir("cleanup");
        let old = dir.join("aissh-aisshd-2020-01-01.log");
        let recent = dir.join(format!(
            "aissh-aisshd-{}.log",
            Local::now().date_naive().format("%Y-%m-%d")
        ));
        let unrelated = dir.join("notes.log");
        fs::write(&old, "old").unwrap();
        fs::write(&recent, "recent").unwrap();
        fs::write(&unrelated, "keep").unwrap();

        cleanup_old_logs(&dir, 14).unwrap();

        assert!(!old.exists());
        assert!(recent.exists());
        assert!(unrelated.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn daily_writer_creates_and_appends_to_a_restricted_file() {
        let dir = temp_dir("writer");
        let mut writer = open_daily(&dir, "aisshd").unwrap();
        writer.write_all(b"first\n").unwrap();
        writer.write_all(b"second\n").unwrap();
        writer.flush().unwrap();

        let path = dir.join(format!(
            "aissh-aisshd-{}.log",
            Local::now().date_naive().format("%Y-%m-%d")
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), "first\nsecond\n");
        permissions::check(&path, 0o600).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn frontend_fields_are_truncated_on_a_character_boundary() {
        let long = "中".repeat(MAX_FRONTEND_FIELD_BYTES);
        let truncated = truncate_field(&long);
        assert!(truncated.ends_with("(truncated)"));
        assert!(truncated.len() <= MAX_FRONTEND_FIELD_BYTES + 32);
        assert!(truncated.is_char_boundary(truncated.len()));
    }

    #[test]
    fn sensitive_json_keys_are_redacted_recursively() {
        let value = serde_json::json!({
            "operation": "config_save",
            "password": "secret",
            "auth": { "Passphrase": "abc", "token": "t", "host": "example" },
            "items": [{ "apiKey": "k", "name": "ok" }],
        });
        let redacted = redact_json(&value);
        assert_eq!(redacted["password"], "[redacted]");
        assert_eq!(redacted["auth"]["Passphrase"], "[redacted]");
        assert_eq!(redacted["auth"]["token"], "[redacted]");
        assert_eq!(redacted["auth"]["host"], "example");
        assert_eq!(redacted["items"][0]["apiKey"], "[redacted]");
        assert_eq!(redacted["items"][0]["name"], "ok");
    }

    #[test]
    fn free_form_error_text_redacts_credentials() {
        let text = "auth failed password=s3cret token: abc123 Bearer xyz789 https://alice:pw@example.com/path";
        let redacted = redact_text(text);
        assert!(!redacted.contains("s3cret"));
        assert!(!redacted.contains("abc123"));
        assert!(!redacted.contains("xyz789"));
        assert!(!redacted.contains("alice:pw"));
        assert!(redacted.contains("auth failed"));
        assert!(redacted.contains("https://[redacted]@example.com/path"));
    }

    #[test]
    fn error_text_drops_url_queries_and_is_capped() {
        let text = "download failed for https://github.com/a/b/releases/download/v1/x.exe?signature=abc123&expires=1 after 3 tries";
        let cleaned = sanitize_error_text(text);
        assert!(!cleaned.contains("abc123"));
        assert!(!cleaned.contains("signature="));
        assert!(cleaned.contains("https://github.com/a/b/releases/download/v1/x.exe"));
        assert!(cleaned.contains("after 3 tries"));

        let long = format!("{} {}", "x".repeat(2000), "password=s3cret");
        let cleaned = sanitize_error_text(&long);
        assert!(!cleaned.contains("s3cret"));
        assert!(cleaned.len() <= MAX_ERROR_TEXT_BYTES);
        assert!(cleaned.ends_with("(truncated)"));
    }

    #[test]
    fn client_side_error_codes_are_distinguished_from_faults() {
        for code in [
            "SESSION_BUSY",
            "SESSION_NOT_FOUND",
            "SESSION_CLOSED",
            "SESSION_DISCONNECTED",
            "TARGET_NOT_FOUND",
            "COMMAND_NOT_FOUND",
            "COMMAND_NOT_RUNNING",
            "PTY_NOT_OPEN",
            "FILE_EXISTS",
            "FILE_NOT_FOUND",
            "PERMISSION_DENIED",
            "INTERACTIVE_REQUIRED",
            "INVALID_ARGUMENT",
            "SFTP_UNAVAILABLE",
        ] {
            assert!(is_client_error(code), "{code} must be a client error");
        }
        for code in [
            "AUTH_FAILED",
            "SSH_ERROR",
            "REMOTE_COMMAND_FAILED",
            "REMOTE_TIMEOUT",
            "LOCAL_IO_ERROR",
            "INTERNAL",
            "PROTOCOL_MISMATCH",
            "DAEMON_UNAVAILABLE",
            "UNKNOWN_THING",
        ] {
            assert!(!is_client_error(code), "{code} must stay an error");
        }
    }
}
