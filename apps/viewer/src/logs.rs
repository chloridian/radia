use std::{
    collections::VecDeque,
    env, fmt, str,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use mcp::{LogEntry, LogLevel, LogQuery, Logs};
use tracing::{
    Event, Level, Subscriber,
    field::{Field, Visit},
};
use tracing_subscriber::{
    field::RecordFields,
    filter::{LevelFilter, Targets},
    fmt::{self as log_fmt, FormatFields, format::Writer, time::FormatTime},
    layer::{Context, Layer},
    prelude::*,
};

const MAX_ENTRIES: usize = 2000;
const MAX_BYTES: usize = 1024 * 1024;
const MAX_MESSAGE_BYTES: usize = 2048;

const MAX_FIELD_BYTES: usize = 512;

#[derive(Clone, Copy)]
struct Uptime(Instant);

impl FormatTime for Uptime {
    fn format_time(&self, writer: &mut Writer<'_>) -> fmt::Result {
        let elapsed = self.0.elapsed();
        let total = elapsed.as_secs();
        let hours = total / 3600;
        let minutes = (total / 60) % 60;
        let seconds = total % 60;
        let millis = elapsed.subsec_millis();
        write!(writer, "{hours:02}:{minutes:02}:{seconds:02}.{millis:03}")
    }
}

struct SafeFields;

impl<'writer> FormatFields<'writer> for SafeFields {
    fn format_fields<R: RecordFields>(&self, writer: Writer<'writer>, fields: R) -> fmt::Result {
        let mut visitor = SafeVisitor { writer, is_empty: true, result: Ok(()) };
        fields.record(&mut visitor);
        visitor.result
    }
}

struct SafeVisitor<'a> {
    writer: Writer<'a>,
    is_empty: bool,
    result: fmt::Result,
}

impl SafeVisitor<'_> {
    fn write_field(&mut self, field: &Field, args: fmt::Arguments<'_>) {
        if self.result.is_err() {
            return;
        }
        if self.is_empty {
            self.is_empty = false;
        } else if let Err(error) = self.writer.write_str(" ") {
            self.result = Err(error);
            return;
        }
        let name = field.name();
        if name != "message" {
            let trimmed = name.strip_prefix("r#").unwrap_or(name);
            if let Err(error) = write!(self.writer, "{trimmed}=") {
                self.result = Err(error);
                return;
            }
        }
        let mut sanitized = SanitizedWriter {
            writer: &mut self.writer,
            remaining: MAX_FIELD_BYTES,
            truncated: false,
        };
        self.result = fmt::write(&mut sanitized, args);
    }
}

impl Visit for SafeVisitor<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.write_field(field, format_args!("{value}"));
        } else {
            self.write_field(field, format_args!("{value:?}"));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.write_field(field, format_args!("{value:?}"));
    }
}

struct SanitizedWriter<'a, 'b> {
    writer: &'a mut Writer<'b>,
    remaining: usize,
    truncated: bool,
}

impl SanitizedWriter<'_, '_> {
    fn write_piece(&mut self, piece: &str) -> fmt::Result {
        if self.truncated {
            return Ok(());
        }
        if piece.len() > self.remaining {
            self.truncated = true;
            self.remaining = 0;
            return self.writer.write_str("...");
        }
        self.remaining -= piece.len();
        self.writer.write_str(piece)
    }
}

impl fmt::Write for SanitizedWriter<'_, '_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for ch in text.chars() {
            if self.truncated {
                return Ok(());
            }
            if ch.is_control() {
                let mut buf = [0u8; 10];
                let mut len = 0;
                for escaped in ch.escape_default() {
                    len += escaped.encode_utf8(&mut buf[len..]).len();
                }
                if let Ok(piece) = str::from_utf8(&buf[..len]) {
                    self.write_piece(piece)?;
                }
            } else {
                let mut buf = [0u8; 4];
                self.write_piece(ch.encode_utf8(&mut buf))?;
            }
        }
        Ok(())
    }
}

pub struct LogBuffer {
    started: Instant,
    entries: Mutex<Entries>,
}

#[derive(Default)]
struct Entries {
    entries: VecDeque<Entry>,
    bytes: usize,
    next: u64,
    removed: u64,
}

struct Entry {
    number: u64,
    uptime: Duration,
    level: LogLevel,
    target: &'static str,
    message: String,
}

struct MemoryLayer(Arc<LogBuffer>);

impl Entry {
    fn bytes(&self) -> usize {
        size_of::<Self>() + self.target.len() + self.message.len()
    }
}

impl LogBuffer {
    fn new(started: Instant) -> Self {
        Self { started, entries: Mutex::new(Entries::default()) }
    }

    fn push(&self, level: LogLevel, target: &'static str, mut message: String) {
        if message.len() > MAX_MESSAGE_BYTES {
            let mut end = MAX_MESSAGE_BYTES;
            while !message.is_char_boundary(end) {
                end -= 1;
            }
            message.truncate(end);
            message.push_str("...");
        }
        let uptime = self.started.elapsed();
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.next += 1;
        let entry = Entry { number: entries.next, uptime, level, target, message };
        entries.bytes += entry.bytes();
        entries.entries.push_back(entry);
        while entries.entries.len() > MAX_ENTRIES || entries.bytes > MAX_BYTES {
            let Some(removed) = entries.entries.pop_front() else {
                break;
            };
            entries.bytes -= removed.bytes();
            entries.removed += 1;
        }
    }

    pub fn query(&self, query: LogQuery) -> Logs {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let selected: Vec<LogEntry> = entries
            .entries
            .iter()
            .filter(|entry| entry.number > query.after && entry.level >= query.min_level)
            .take(query.limit)
            .map(|entry| LogEntry {
                number: entry.number,
                uptime_ms: u64::try_from(entry.uptime.as_millis()).unwrap_or(u64::MAX),
                level: entry.level,
                target: entry.target.to_owned(),
                message: entry.message.clone(),
            })
            .collect();
        let next_after = match selected.last() {
            Some(last) if selected.len() == query.limit => last.number,
            _ => entries.next,
        };
        Logs { entries: selected, next_after, removed: entries.removed }
    }
}

impl<S: Subscriber> Layer<S> for MemoryLayer {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let mut message = String::new();
        if SafeFields.format_fields(Writer::new(&mut message), event).is_err() {
            message.push_str(" (formatting failed)");
        }
        let metadata = event.metadata();
        self.0.push(level(*metadata.level()), metadata.target(), message);
    }
}

pub fn init() -> Arc<LogBuffer> {
    let filter = match env::var("RUST_LOG").ok().and_then(|value| value.parse::<LevelFilter>().ok())
    {
        Some(level) => Targets::new().with_default(level),
        None => Targets::new()
            .with_default(LevelFilter::WARN)
            .with_target("assets", LevelFilter::INFO)
            .with_target("radia", LevelFilter::INFO)
            .with_target("render", LevelFilter::INFO),
    };
    let started = Instant::now();
    let buffer = Arc::new(LogBuffer::new(started));
    tracing_subscriber::registry()
        .with(log_fmt::layer().fmt_fields(SafeFields).with_timer(Uptime(started)))
        .with(MemoryLayer(Arc::clone(&buffer)))
        .with(filter)
        .init();
    buffer
}

fn level(level: Level) -> LogLevel {
    match level {
        Level::TRACE => LogLevel::Trace,
        Level::DEBUG => LogLevel::Debug,
        Level::INFO => LogLevel::Info,
        Level::WARN => LogLevel::Warn,
        Level::ERROR => LogLevel::Error,
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use tracing::{subscriber, warn};

    use super::*;

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("buffer lock poisoned").extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn log_fields_escape_controls_and_bound_length() {
        let buffer = Buffer::default();
        let writer = buffer.clone();
        let dispatch = tracing_subscriber::registry().with(
            log_fmt::layer()
                .fmt_fields(SafeFields)
                .without_time()
                .with_ansi(false)
                .with_writer(move || writer.clone()),
        );
        let huge = "x".repeat(MAX_FIELD_BYTES * 3);
        subscriber::with_default(dispatch, || {
            warn!(origin = "a\r\nb\x1b[31m\u{9b}c", raw = %"d\r\ne\x1b", "head\nfake");
            warn!(big = %huge, "bounded");
        });
        let output =
            String::from_utf8(buffer.0.lock().expect("buffer lock poisoned").clone()).unwrap();
        let lines: Vec<&str> = output.lines().collect();
        assert_eq!(lines.len(), 2, "{output}");
        assert!(!output.contains('\r'));
        assert!(!output.contains('\x1b'));
        assert!(!output.contains('\u{9b}'));
        assert!(lines[0].contains(r"\u{1b}"));
        assert!(lines[0].contains(r"\u{9b}"));
        assert!(lines[0].contains(r"head\nfake"));
        assert!(lines[1].contains("..."));
        assert!(lines[1].len() < MAX_FIELD_BYTES + 128);
    }

    #[test]
    fn buffer_keeps_newest_entries_within_limits() {
        let buffer = LogBuffer::new(Instant::now());
        for index in 0..MAX_ENTRIES + 5 {
            let level = if index % 2 == 0 { LogLevel::Warn } else { LogLevel::Debug };
            buffer.push(level, "viewer", index.to_string());
        }
        let all = LogQuery { after: 0, min_level: LogLevel::Trace, limit: 3 };
        let logs = buffer.query(all);
        assert_eq!(logs.removed, 5);
        let numbers: Vec<u64> = logs.entries.iter().map(|entry| entry.number).collect();
        assert_eq!(numbers, [6, 7, 8]);
        assert_eq!(logs.next_after, 8);
        let warnings = buffer.query(LogQuery { min_level: LogLevel::Warn, after: 8, limit: 100 });
        assert!(warnings.entries.iter().all(|entry| entry.level == LogLevel::Warn));
        assert_eq!(warnings.entries.first().map(|entry| entry.number), Some(9));
        let last = buffer.query(LogQuery { after: 2005, ..all });
        assert_eq!((last.entries.len(), last.next_after), (0, 2005));
        for _ in 0..MAX_ENTRIES {
            buffer.push(LogLevel::Error, "viewer", "x".repeat(MAX_BYTES));
        }
        let entries = buffer.entries.lock().unwrap();
        assert!(entries.bytes <= MAX_BYTES);
        assert!(entries.entries.len() < MAX_ENTRIES);
        let longest = entries.entries.iter().map(|entry| entry.message.len()).max();
        assert_eq!(longest, Some(MAX_MESSAGE_BYTES + "...".len()));
    }
}
