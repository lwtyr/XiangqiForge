use std::collections::VecDeque;
use std::time::{Duration, Instant};

use xiangqi_engine::LogDir;

const MAX_ENTRIES: usize = 1024;
const MAX_BYTES: usize = 1024 * 1024;
const MAX_LINE_BYTES: usize = 4096;

pub struct LogEntry {
    pub elapsed: Duration,
    pub direction: Option<LogDir>,
    pub line: String,
}

pub struct LogStore {
    pub entries: VecDeque<LogEntry>,
    pub discarded: usize,
    bytes: usize,
    started: Instant,
}

impl Default for LogStore {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            discarded: 0,
            bytes: 0,
            started: Instant::now(),
        }
    }
}

impl LogStore {
    pub fn push(&mut self, direction: Option<LogDir>, line: impl Into<String>) {
        let mut line = line.into().replace(['\r', '\n'], " ");
        if line.len() > MAX_LINE_BYTES {
            let mut boundary = MAX_LINE_BYTES;
            while !line.is_char_boundary(boundary) {
                boundary -= 1;
            }
            line.truncate(boundary);
            line.push_str(" …");
        }
        self.bytes += line.len();
        self.entries.push_back(LogEntry {
            elapsed: self.started.elapsed(),
            direction,
            line,
        });
        while self.entries.len() > MAX_ENTRIES || self.bytes > MAX_BYTES {
            if let Some(entry) = self.entries.pop_front() {
                self.bytes -= entry.line.len();
                self.discarded += 1;
            }
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
        self.discarded = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_storage_is_bounded_by_count_and_bytes() {
        let mut logs = LogStore::default();
        for number in 0..2000 {
            logs.push(None, number.to_string());
        }
        assert_eq!(logs.entries.len(), MAX_ENTRIES);
        assert_eq!(logs.entries.back().unwrap().line, "1999");
        assert_eq!(logs.discarded, 2000 - MAX_ENTRIES);
        for _ in 0..1000 {
            logs.push(Some(LogDir::Received), "棋".repeat(3000));
        }
        assert!(logs.bytes <= MAX_BYTES);
        assert!(logs.entries.len() < MAX_ENTRIES);
        assert!(logs.entries.back().unwrap().line.ends_with('…'));
        logs.clear();
        assert!(logs.entries.is_empty());
        assert_eq!(logs.bytes, 0);
        assert_eq!(logs.discarded, 0);
    }
}
