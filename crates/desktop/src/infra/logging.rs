use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

use chrono::Utc;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::prelude::*;

const MAX_LOG_ENTRIES: usize = 250;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    pub timestamp: String,
    pub level: String,
    pub target: String,
    pub message: String,
}

#[derive(Clone, Default)]
pub struct TracingRingBuffer {
    entries: Arc<Mutex<VecDeque<LogEntry>>>,
}

impl TracingRingBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, entry: LogEntry) {
        if let Ok(mut guard) = self.entries.lock() {
            if guard.len() >= MAX_LOG_ENTRIES {
                guard.pop_front();
            }
            guard.push_back(entry);
        }
    }

    pub fn snapshot(&self) -> Vec<LogEntry> {
        self.entries
            .lock()
            .map(|g| g.iter().rev().cloned().collect())
            .unwrap_or_default()
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.clear();
        }
    }
}

pub struct TracingRingLayer {
    buffer: TracingRingBuffer,
}

impl TracingRingLayer {
    pub fn new(buffer: TracingRingBuffer) -> Self {
        Self { buffer }
    }
}

#[derive(Default)]
struct FieldVisitor {
    message: String,
    extras: Vec<String>,
}

impl Visit for FieldVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        } else {
            self.extras.push(format!("{}={}", field.name(), value));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.extras.push(format!("{}={:?}", field.name(), value));
        }
    }
}

impl<S: Subscriber> Layer<S> for TracingRingLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let level = match *meta.level() {
            Level::ERROR => "ERROR",
            Level::WARN => "WARN",
            Level::INFO => "INFO",
            Level::DEBUG => "DEBUG",
            Level::TRACE => "TRACE",
        };
        let mut visitor = FieldVisitor::default();
        event.record(&mut visitor);

        let full_msg = if visitor.extras.is_empty() {
            visitor.message
        } else if visitor.message.is_empty() {
            visitor.extras.join(" ")
        } else {
            format!("{} ({})", visitor.message, visitor.extras.join(", "))
        };

        self.buffer.push(LogEntry {
            timestamp: Utc::now().format("%H:%M:%S").to_string(),
            level: level.to_string(),
            target: meta.target().to_string(),
            message: full_msg,
        });
    }
}

static GLOBAL_RING: OnceLock<TracingRingBuffer> = OnceLock::new();

pub fn init_desktop_tracing() -> TracingRingBuffer {
    GLOBAL_RING
        .get_or_init(|| {
            let buffer = TracingRingBuffer::new();
            let ring_layer = TracingRingLayer::new(buffer.clone());
            let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("qioqio_desktop=info,warn"));
            let subscriber = tracing_subscriber::registry()
                .with(env_filter)
                .with(ring_layer)
                .with(tracing_subscriber::fmt::layer().with_target(true).compact());
            let _ = tracing::subscriber::set_global_default(subscriber);
            buffer
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_layer_captures_structured_events() {
        let buffer = TracingRingBuffer::new();
        let subscriber =
            tracing_subscriber::registry().with(TracingRingLayer::new(buffer.clone()));
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(thread = "th-1", "preset loaded");
            tracing::warn!("rate limit simulated");
        });

        let entries = buffer.snapshot();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].level, "WARN");
        assert!(entries[0].message.contains("rate limit simulated"));
        assert_eq!(entries[1].level, "INFO");
        assert!(entries[1].message.contains("preset loaded"));
    }
}
