use std::fmt;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

static MAX_LEVEL: AtomicU64 = AtomicU64::new(3); // 1=ERROR, 2=WARN, 3=INFO, 4=DEBUG, 5=TRACE

fn level_num(l: &Level) -> u64 {
    match *l {
        Level::ERROR => 1,
        Level::WARN => 2,
        Level::INFO => 3,
        Level::DEBUG => 4,
        Level::TRACE => 5,
    }
}

fn parse_env_level() -> u64 {
    let raw = match std::env::var("RUST_LOG") {
        Ok(v) if !v.trim().is_empty() => v,
        _ => return 3,
    };
    let lower = raw.to_ascii_lowercase();
    if lower.contains("trace") {
        5
    } else if lower.contains("debug") {
        4
    } else if lower.contains("warn") {
        2
    } else if lower.contains("error") {
        1
    } else {
        3
    }
}

struct MsgVisitor {
    buf: String,
}

impl Visit for MsgVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            let _ = std::fmt::Write::write_fmt(&mut self.buf, format_args!("{value:?}"));
        } else {
            let _ = std::fmt::Write::write_fmt(
                &mut self.buf,
                format_args!(" {}={value:?}", field.name()),
            );
        }
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.buf.push_str(value);
        } else {
            let _ = std::fmt::Write::write_fmt(
                &mut self.buf,
                format_args!(" {}={value}", field.name()),
            );
        }
    }
}

struct MinimalLogger;

impl Subscriber for MinimalLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        level_num(metadata.level()) <= MAX_LEVEL.load(Ordering::Relaxed)
    }
    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _span: &Id, _values: &Record<'_>) {}
    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}
    fn event(&self, event: &Event<'_>) {
        if !self.enabled(event.metadata()) {
            return;
        }
        let mut vis = MsgVisitor {
            buf: String::new(),
        };
        event.record(&mut vis);
        let ts = osupvm_core::time::now_rfc3339();
        let lvl = match *event.metadata().level() {
            Level::ERROR => "ERROR",
            Level::WARN => "WARN",
            Level::INFO => "INFO",
            Level::DEBUG => "DEBUG",
            Level::TRACE => "TRACE",
        };
        let mut err = std::io::stderr().lock();
        let _ = writeln!(err, "{ts} {lvl} {}: {}", event.metadata().target(), vis.buf);
    }
    fn enter(&self, _span: &Id) {}
    fn exit(&self, _span: &Id) {}
}

pub fn init() {
    MAX_LEVEL.store(parse_env_level(), Ordering::Relaxed);
    let _ = tracing::subscriber::set_global_default(MinimalLogger);
}
