//! Structured JSON Lines (JSONL) diagnostic logging built on `tracing`.
//!
//! Aligns with DotsKit's structured JSONL format (`timestamp`, `level`, `category`,
//! `message`, `properties`, `exception`, optional `spans`) so host tools like DotsKit
//! can share a single log file with `syncup` via `SYNCUP_LOG_FILE` / [`LogTarget::ExternalFile`],
//! or stream JSONL over `stderr` (`LogTarget::Stderr`).
//!
//! Standalone workspace runs write to `.syncup/logs/syncup-YYYYMMDD-HHMMSS-mmm.jsonl`,
//! add `.syncup/logs/` to `<git_dir>/info/exclude`, and retain at most `MAX_RETAINED_LOGS` (20) files.

use std::backtrace::Backtrace;
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::panic;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::{DefaultGuard, Interest};
use tracing::{Event, Level, Metadata, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::prelude::*;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::Registry;

use crate::error::CoreError;

/// Environment variable controlling diagnostic log verbosity (`trace`, `debug`, `info`, `warn`, `error`, `off`).
pub const LOG_ENV_VAR: &str = "SYNCUP_LOG";
/// Environment variable redirecting diagnostic JSONL output to an explicit file path or `stderr`/`-`.
pub const LOG_FILE_ENV_VAR: &str = "SYNCUP_LOG_FILE";
/// Environment variable selecting the built-in diagnostic log format (`jsonl` or `compact`).
pub const LOG_FORMAT_ENV_VAR: &str = "SYNCUP_LOG_FORMAT";
/// Workspace-relative directory where rotated JSONL diagnostic logs are stored.
pub const LOGS_FOLDER: &str = ".syncup/logs";
/// Filename prefix for rotated JSONL logs.
pub const LOG_FILE_PREFIX: &str = "syncup-";
/// Maximum number of rotated log files kept in [`LOGS_FOLDER`].
pub const MAX_RETAINED_LOGS: usize = 20;

static PANIC_HOOK_ONCE: Once = Once::new();

/// Diagnostic log severity threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Off,
}

impl LogLevel {
    /// Parses a verbosity string (e.g. from `SYNCUP_LOG`), matching DotsKit semantics.
    ///
    /// Returns `None` when unset or whitespace-only; unrecognised non-empty values fall back to `Info`.
    pub fn parse(value: Option<&str>) -> Option<Self> {
        let trimmed = value?.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(match trimmed.to_ascii_lowercase().as_str() {
            "trace" => Self::Trace,
            "debug" => Self::Debug,
            "info" | "information" => Self::Info,
            "warn" | "warning" => Self::Warn,
            "error" | "critical" => Self::Error,
            "none" | "off" => Self::Off,
            _ => Self::Info,
        })
    }

    /// Returns `true` when an event with `level` meets or exceeds this threshold.
    pub fn matches(self, level: &Level) -> bool {
        let event_level = match *level {
            Level::TRACE => Self::Trace,
            Level::DEBUG => Self::Debug,
            Level::INFO => Self::Info,
            Level::WARN => Self::Warn,
            Level::ERROR => Self::Error,
        };
        self != Self::Off && event_level >= self
    }

    /// Maps a [`tracing::Level`] into [`LogLevel`].
    pub fn from_tracing(level: &Level) -> Self {
        match *level {
            Level::TRACE => Self::Trace,
            Level::DEBUG => Self::Debug,
            Level::INFO => Self::Info,
            Level::WARN => Self::Warn,
            Level::ERROR => Self::Error,
        }
    }

    /// Returns the DotsKit-compatible level label (`Trace`, `Debug`, `Information`, `Warning`, `Error`, `None`).
    pub fn as_dotskit_str(self) -> &'static str {
        match self {
            Self::Trace => "Trace",
            Self::Debug => "Debug",
            Self::Info => "Information",
            Self::Warn => "Warning",
            Self::Error => "Error",
            Self::Off => "None",
        }
    }
}

/// Built-in output formats for diagnostic logging.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogFormat {
    /// DotsKit-compatible JSON Lines (`timestamp`, `level`, `category`, `message`, `properties`, `spans`, `exception`).
    #[default]
    Jsonl,
    /// Single-line human-readable text (`<timestamp> [<level>] <category>: <message>`).
    Compact,
}

impl LogFormat {
    /// Parses a format selector from `SYNCUP_LOG_FORMAT`, defaulting to [`LogFormat::Jsonl`].
    pub fn parse(value: Option<&str>) -> Self {
        let Some(trimmed) = value.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::Jsonl;
        };
        match trimmed.to_ascii_lowercase().as_str() {
            "compact" | "text" | "plain" => Self::Compact,
            _ => Self::Jsonl,
        }
    }
}

/// Destination for structured JSONL diagnostic records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogTarget {
    /// Diagnostic output is turned off.
    Disabled,
    /// Workspace-managed rotating JSONL log in `.syncup/logs/` with `<git_dir>/info/exclude` management.
    ManagedFile {
        path: PathBuf,
        workspace_root: Option<PathBuf>,
        max_retained_logs: usize,
    },
    /// Host-owned external log file appended in-place without rotation or `.git/info/exclude` changes.
    ExternalFile(PathBuf),
    /// Standard error stream emitting one JSONL object per line for parent-process ingestion.
    Stderr,
}

/// Resolved diagnostic logging configuration from `--verbose`, `SYNCUP_LOG`, `SYNCUP_LOG_FILE`, and workspace root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogSettings {
    pub min_level: LogLevel,
    pub target: LogTarget,
    pub format: LogFormat,
}

impl LogSettings {
    /// Returns a disabled configuration that writes no files and emits no events.
    pub fn disabled() -> Self {
        Self {
            min_level: LogLevel::Off,
            target: LogTarget::Disabled,
            format: LogFormat::Jsonl,
        }
    }

    /// Overrides the built-in formatter preset while keeping level and destination.
    pub fn with_format(mut self, format: LogFormat) -> Self {
        self.format = format;
        self
    }

    /// Returns `true` when logging is active and bound to an enabled destination.
    pub fn is_enabled(&self) -> bool {
        self.min_level != LogLevel::Off && !matches!(self.target, LogTarget::Disabled)
    }

    /// Returns the destination file path when logging targets a file.
    pub fn log_file_path(&self) -> Option<&Path> {
        match &self.target {
            LogTarget::ManagedFile { path, .. } | LogTarget::ExternalFile(path) => Some(path),
            LogTarget::Disabled | LogTarget::Stderr => None,
        }
    }

    /// Resolves settings using `SystemTime::now()`.
    pub fn resolve(
        verbose: bool,
        env_level: Option<&str>,
        env_file: Option<&str>,
        workspace_root: Option<&Path>,
    ) -> Self {
        Self::resolve_at(
            verbose,
            env_level,
            env_file,
            workspace_root,
            SystemTime::now(),
        )
    }

    /// Resolves settings with an explicit timestamp (deterministic for tests).
    pub fn resolve_at(
        verbose: bool,
        env_level: Option<&str>,
        env_file: Option<&str>,
        workspace_root: Option<&Path>,
        now: SystemTime,
    ) -> Self {
        let parsed = LogLevel::parse(env_level);
        if parsed == Some(LogLevel::Off) {
            return Self::disabled();
        }

        let min_level = if verbose {
            match parsed {
                Some(LogLevel::Trace) => LogLevel::Trace,
                _ => LogLevel::Debug,
            }
        } else {
            parsed.unwrap_or(LogLevel::Info)
        };

        if let Some(raw_file) = env_file.map(str::trim).filter(|s| !s.is_empty()) {
            let target = if raw_file.eq_ignore_ascii_case("stderr") || raw_file == "-" {
                LogTarget::Stderr
            } else {
                LogTarget::ExternalFile(PathBuf::from(raw_file))
            };
            return Self {
                min_level,
                target,
                format: LogFormat::Jsonl,
            };
        }

        let Some(root) = workspace_root else {
            return Self::disabled();
        };

        let stamp = format_utc_filename_stamp(now);
        let file_name = format!("{LOG_FILE_PREFIX}{stamp}.jsonl");
        let path = root.join(LOGS_FOLDER).join(file_name);

        Self {
            min_level,
            target: LogTarget::ManagedFile {
                path,
                workspace_root: Some(root.to_path_buf()),
                max_retained_logs: MAX_RETAINED_LOGS,
            },
            format: LogFormat::Jsonl,
        }
    }
}

/// Formats `ts` as `YYYY-MM-DDTHH:MM:SS.mmmZ` in UTC.
pub fn format_utc_rfc3339(ts: SystemTime) -> String {
    let (year, month, day, hour, minute, second, millis) = utc_parts(ts);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Formats `ts` as `YYYYMMDD-HHMMSS-mmm` in UTC for log filenames.
pub fn format_utc_filename_stamp(ts: SystemTime) -> String {
    let (year, month, day, hour, minute, second, millis) = utc_parts(ts);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}-{millis:03}")
}

fn utc_parts(ts: SystemTime) -> (i64, u32, u32, u32, u32, u32, u32) {
    let dur = ts.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let days = (total_secs / 86_400) as i64;
    let rem = (total_secs % 86_400) as u32;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    (year, month, day, hour, minute, second, millis)
}

// Howard Hinnant's civil-from-days conversion (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

/// Keeps tool-owned folders (e.g. `.syncup/logs/`) out of `git status` via `<git_dir>/info/exclude`.
///
/// Handles regular `.git` directories as well as worktree/submodule `.git` files (`gitdir:` + `commondir`).
/// I/O errors are ignored so logging never aborts an operation.
pub fn ensure_git_excluded(root: &Path, rule: &str) {
    let Some(git_dir) = resolve_git_dir(root) else {
        return;
    };
    let info_dir = git_dir.join("info");
    let exclude = info_dir.join("exclude");
    let existing = fs::read_to_string(&exclude).ok();
    if existing
        .as_ref()
        .is_some_and(|text| text.lines().any(|line| line == rule))
    {
        return;
    }
    if fs::create_dir_all(&info_dir).is_err() {
        return;
    }
    let needs_leading_newline = existing
        .as_ref()
        .is_some_and(|text| !text.is_empty() && !text.ends_with('\n'));
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&exclude) {
        let _ = if needs_leading_newline {
            writeln!(file, "\n{rule}")
        } else {
            writeln!(file, "{rule}")
        };
    }
}

fn resolve_git_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    if !dot_git.is_file() {
        return None;
    }
    let content = fs::read_to_string(&dot_git).ok()?;
    let pointer = content.trim().strip_prefix("gitdir:")?.trim();
    if pointer.is_empty() {
        return None;
    }
    let pointer_path = Path::new(pointer);
    let mut git_dir = if pointer_path.is_absolute() {
        pointer_path.to_path_buf()
    } else {
        root.join(pointer_path)
    };
    let commondir_file = git_dir.join("commondir");
    if commondir_file.is_file() {
        if let Ok(common_raw) = fs::read_to_string(&commondir_file) {
            let trimmed = common_raw.trim();
            if !trimmed.is_empty() {
                let common_path = Path::new(trimmed);
                git_dir = if common_path.is_absolute() {
                    common_path.to_path_buf()
                } else {
                    git_dir.join(common_path)
                };
            }
        }
    }
    if git_dir.is_dir() {
        Some(git_dir)
    } else {
        None
    }
}

#[derive(Default)]
struct SinkState {
    writer: Option<BufWriter<File>>,
    closed: bool,
}

/// Thread-safe lazy JSONL writer supporting managed rotation, host external files, and `stderr`.
struct JsonLinesSink {
    target: LogTarget,
    state: Mutex<SinkState>,
}

impl JsonLinesSink {
    fn new(target: LogTarget) -> Self {
        Self {
            target,
            state: Mutex::new(SinkState::default()),
        }
    }

    fn write_line(&self, line: &str) {
        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        if guard.closed {
            return;
        }
        match &self.target {
            LogTarget::Disabled => {}
            LogTarget::Stderr => {
                let mut err = io::stderr().lock();
                let _ = writeln!(err, "{line}");
                let _ = err.flush();
            }
            LogTarget::ManagedFile {
                path,
                workspace_root,
                max_retained_logs,
            } => {
                if guard.writer.is_none() {
                    if let Some(root) = workspace_root {
                        ensure_git_excluded(root, &format!("{LOGS_FOLDER}/"));
                    }
                    if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                        if fs::create_dir_all(dir).is_err() {
                            return;
                        }
                        prune_old_logs(dir, *max_retained_logs);
                    }
                    match OpenOptions::new().create(true).append(true).open(path) {
                        Ok(file) => guard.writer = Some(BufWriter::new(file)),
                        Err(_) => return,
                    }
                }
                write_buffered(&mut guard.writer, line);
            }
            LogTarget::ExternalFile(path) => {
                if guard.writer.is_none() {
                    if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                        if fs::create_dir_all(dir).is_err() {
                            return;
                        }
                    }
                    match OpenOptions::new().create(true).append(true).open(path) {
                        Ok(file) => guard.writer = Some(BufWriter::new(file)),
                        Err(_) => return,
                    }
                }
                write_buffered(&mut guard.writer, line);
            }
        }
    }

    fn close(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.closed = true;
            if let Some(mut writer) = guard.writer.take() {
                let _ = writer.flush();
            }
        }
    }
}

fn write_buffered(writer: &mut Option<BufWriter<File>>, line: &str) {
    if let Some(w) = writer.as_mut() {
        let _ = w.write_all(line.as_bytes());
        let _ = w.write_all(b"\n");
        let _ = w.flush();
    }
}

fn prune_old_logs(dir: &Path, max_retained: usize) {
    if max_retained == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| {
                        name.starts_with(LOG_FILE_PREFIX) && name.ends_with(".jsonl")
                    })
        })
        .collect();
    // Sort newest first lexically (YYYYMMDD-HHMMSS-mmm guarantees chronological order).
    files.sort_by(|a, b| b.cmp(a));
    for old in files.into_iter().skip(max_retained - 1) {
        let _ = fs::remove_file(old);
    }
}

struct JsonFieldVisitor {
    message: Option<String>,
    exception: Option<String>,
    fields: BTreeMap<String, Value>,
}

impl JsonFieldVisitor {
    fn new() -> Self {
        Self {
            message: None,
            exception: None,
            fields: BTreeMap::new(),
        }
    }

    fn insert(&mut self, field: &Field, value: Value) {
        match field.name() {
            "message" => self.message = Some(value_to_string(value)),
            "exception" => self.exception = Some(value_to_string(value)),
            other => {
                self.fields.insert(other.to_string(), value);
            }
        }
    }
}

fn value_to_string(value: Value) -> String {
    match value {
        Value::String(s) => s,
        other => other.to_string(),
    }
}

impl Visit for JsonFieldVisitor {
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.insert(field, Value::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.insert(field, Value::from(value));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        let json = serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(value.to_string()));
        self.insert(field, json);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.insert(field, Value::Bool(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.insert(field, Value::String(value.to_string()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.insert(field, Value::String(format!("{value:?}")));
    }
}

#[derive(Default)]
struct SpanFields(BTreeMap<String, Value>);

/// Active span frame attached to a [`LogRecord`].
#[derive(Debug, Clone, Serialize)]
pub struct SpanRecord {
    pub name: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, Value>,
}

/// Format-agnostic diagnostic event passed to a consumer [`LogFormatter`].
pub struct LogRecord<'a> {
    pub timestamp: &'a str,
    pub level: LogLevel,
    pub category: &'a str,
    pub message: &'a str,
    pub properties: &'a BTreeMap<String, Value>,
    pub spans: &'a [SpanRecord],
    pub exception: Option<&'a str>,
}

/// Extensible Strategy formatting a [`LogRecord`] into a single line (or `None` to filter out).
pub trait LogFormatter: Send + Sync {
    fn format(&self, record: &LogRecord<'_>) -> Option<String>;
}

/// Default DotsKit-compatible JSON Lines formatter.
#[derive(Debug, Clone, Copy, Default)]
pub struct JsonLinesFormatter;

fn slice_is_empty(spans: &[SpanRecord]) -> bool {
    spans.is_empty()
}

#[derive(Serialize)]
struct JsonLogEntry<'a> {
    timestamp: &'a str,
    level: &'static str,
    category: &'a str,
    message: &'a str,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    properties: &'a BTreeMap<String, Value>,
    #[serde(skip_serializing_if = "slice_is_empty")]
    spans: &'a [SpanRecord],
    #[serde(skip_serializing_if = "Option::is_none")]
    exception: Option<&'a str>,
}

impl LogFormatter for JsonLinesFormatter {
    fn format(&self, record: &LogRecord<'_>) -> Option<String> {
        let entry = JsonLogEntry {
            timestamp: record.timestamp,
            level: record.level.as_dotskit_str(),
            category: record.category,
            message: record.message,
            properties: record.properties,
            spans: record.spans,
            exception: record.exception,
        };
        serde_json::to_string(&entry).ok()
    }
}

/// Compact single-line plain text formatter for terminals or simple log readers.
#[derive(Debug, Clone, Copy, Default)]
pub struct CompactTextFormatter;

impl LogFormatter for CompactTextFormatter {
    fn format(&self, record: &LogRecord<'_>) -> Option<String> {
        let mut line = format!(
            "{} [{}] {}: {}",
            record.timestamp,
            record.level.as_dotskit_str(),
            record.category,
            record.message
        );
        for (k, v) in record.properties {
            line.push(' ');
            line.push_str(k);
            line.push('=');
            line.push_str(&v.to_string());
        }
        if let Some(exc) = record.exception {
            line.push_str(" exception=");
            line.push_str(exc);
        }
        Some(line)
    }
}

/// Adapter letting callers pass a closure as a custom [`LogFormatter`].
pub struct FnLogFormatter<F>(pub F);

impl<F> LogFormatter for FnLogFormatter<F>
where
    F: Fn(&LogRecord<'_>) -> Option<String> + Send + Sync,
{
    fn format(&self, record: &LogRecord<'_>) -> Option<String> {
        (self.0)(record)
    }
}

fn default_formatter(format: LogFormat) -> Arc<dyn LogFormatter> {
    match format {
        LogFormat::Jsonl => Arc::new(JsonLinesFormatter),
        LogFormat::Compact => Arc::new(CompactTextFormatter),
    }
}

/// `tracing_subscriber::Layer` formatting events via a [`LogFormatter`] into [`JsonLinesSink`].
struct JsonLinesLayer {
    min_level: LogLevel,
    sink: Option<Arc<JsonLinesSink>>,
    formatter: Arc<dyn LogFormatter>,
}

impl JsonLinesLayer {
    fn new(
        settings: &LogSettings,
        formatter: Arc<dyn LogFormatter>,
    ) -> (Self, Option<Arc<JsonLinesSink>>) {
        let sink = if settings.is_enabled() {
            Some(Arc::new(JsonLinesSink::new(settings.target.clone())))
        } else {
            None
        };
        let layer = Self {
            min_level: settings.min_level,
            sink: sink.clone(),
            formatter,
        };
        (layer, sink)
    }
}

impl<S> Layer<S> for JsonLinesLayer
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn register_callsite(&self, _metadata: &'static Metadata<'static>) -> Interest {
        // Always evaluate per subscriber so parallel scoped subscribers with distinct levels never interfere.
        Interest::sometimes()
    }

    fn enabled(&self, metadata: &Metadata<'_>, _ctx: Context<'_, S>) -> bool {
        self.sink.is_some() && self.min_level.matches(metadata.level())
    }

    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id) {
            let mut visitor = JsonFieldVisitor::new();
            attrs.record(&mut visitor);
            span.extensions_mut().insert(SpanFields(visitor.fields));
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id) {
            let mut visitor = JsonFieldVisitor::new();
            values.record(&mut visitor);
            let mut exts = span.extensions_mut();
            if let Some(stored) = exts.get_mut::<SpanFields>() {
                stored.0.extend(visitor.fields);
            } else {
                exts.insert(SpanFields(visitor.fields));
            }
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let Some(sink) = &self.sink else {
            return;
        };
        let meta = event.metadata();
        if !self.min_level.matches(meta.level()) {
            return;
        }

        let mut visitor = JsonFieldVisitor::new();
        event.record(&mut visitor);

        let mut spans = Vec::new();
        if let Some(scope) = ctx.event_scope(event) {
            for span in scope.from_root() {
                let fields = span
                    .extensions()
                    .get::<SpanFields>()
                    .map(|sf| sf.0.clone())
                    .unwrap_or_default();
                spans.push(SpanRecord {
                    name: span.name().to_string(),
                    fields,
                });
            }
        }

        let timestamp = format_utc_rfc3339(SystemTime::now());
        let message = visitor.message.unwrap_or_default();
        let record = LogRecord {
            timestamp: &timestamp,
            level: LogLevel::from_tracing(meta.level()),
            category: meta.target(),
            message: &message,
            properties: &visitor.fields,
            spans: &spans,
            exception: visitor.exception.as_deref(),
        };

        if let Some(line) = self.formatter.format(&record) {
            sink.write_line(&line);
        }
    }
}

/// Emits a structured unhandled-panic record with payload, source location, and backtrace.
pub fn record_panic(payload: &str, location: Option<&str>, backtrace: &str) {
    let loc = location.unwrap_or("unknown");
    let formatted = format!("panic at {loc}: {payload}\n{backtrace}");
    tracing::error!(
        panic = true,
        payload,
        location = loc,
        exception = %formatted,
        "unhandled panic"
    );
}

/// Installs a process-wide panic hook (once) that logs unhandled panics via [`record_panic`]
/// before delegating to the previous hook.
pub fn install_panic_hook() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "non-string panic payload".to_string()
            };
            let location = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
            let bt = Backtrace::force_capture().to_string();
            record_panic(&payload, location.as_deref(), &bt);
            prev(info);
        }));
    });
}

/// Logs a top-level [`CoreError`] with a canonical error classification tag (`kind`) and `exception`.
pub fn log_core_error(err: &CoreError) {
    let kind = match err {
        CoreError::InvalidPath { .. } => "invalid_path",
        CoreError::PathEscape { .. } => "path_escape",
        CoreError::DuplicateScope { .. }
        | CoreError::NonNestedOverlap { .. }
        | CoreError::UnclassifiedPaths { .. }
        | CoreError::CycleDetected { .. }
        | CoreError::InvalidSlicer(_) => "planner",
        CoreError::UntrustedOperation { .. } => "untrusted_op",
        CoreError::InvalidStateTransition { .. } => "state_transition",
        CoreError::Journal(_) => "journal",
        CoreError::Git(_) => "git",
        CoreError::Transaction(_) => "transaction",
        CoreError::Diagnostics(_) => "diagnostics",
        CoreError::OperationFailed { .. } => "operation_failed",
        CoreError::Io(_) => "io",
        CoreError::Json(_) => "json",
    };
    tracing::error!(kind, exception = %err, "core operation failed");
}

/// Guard keeping the structured JSONL subscriber alive and flushing on drop.
pub struct LogGuard {
    _default_guard: Option<DefaultGuard>,
    sink: Option<Arc<JsonLinesSink>>,
}

impl LogGuard {
    /// Returns a no-op guard that writes nothing.
    pub fn noop() -> Self {
        Self {
            _default_guard: None,
            sink: None,
        }
    }

    /// Flushes and closes the underlying JSONL sink so subsequent events are ignored.
    pub fn close(&self) {
        if let Some(sink) = &self.sink {
            sink.close();
        }
    }
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        self.close();
    }
}

/// Installs a thread-local structured diagnostic subscriber using `settings.format`.
pub fn install_scoped(settings: &LogSettings) -> LogGuard {
    install_scoped_with_formatter(settings, default_formatter(settings.format))
}

/// Installs a thread-local subscriber with a caller-provided [`LogFormatter`].
pub fn install_scoped_with_formatter(
    settings: &LogSettings,
    formatter: Arc<dyn LogFormatter>,
) -> LogGuard {
    if !settings.is_enabled() {
        return LogGuard::noop();
    }
    let (layer, sink) = JsonLinesLayer::new(settings, formatter);
    let subscriber = Registry::default().with(layer);
    let guard = tracing::subscriber::set_default(subscriber);
    LogGuard {
        _default_guard: Some(guard),
        sink,
    }
}

/// Installs the global diagnostic subscriber and panic hook using `settings.format` (CLI entrypoint).
pub fn init_global(settings: &LogSettings) -> Result<LogGuard, CoreError> {
    init_global_with_formatter(settings, default_formatter(settings.format))
}

/// Installs the global diagnostic subscriber and panic hook with a custom [`LogFormatter`].
pub fn init_global_with_formatter(
    settings: &LogSettings,
    formatter: Arc<dyn LogFormatter>,
) -> Result<LogGuard, CoreError> {
    if !settings.is_enabled() {
        return Ok(LogGuard::noop());
    }
    let (layer, sink) = JsonLinesLayer::new(settings, formatter);
    let subscriber = Registry::default().with(layer);
    tracing::subscriber::set_global_default(subscriber).map_err(|e| {
        CoreError::Diagnostics(format!("failed to install global tracing subscriber: {e}"))
    })?;
    install_panic_hook();
    Ok(LogGuard {
        _default_guard: None,
        sink,
    })
}
