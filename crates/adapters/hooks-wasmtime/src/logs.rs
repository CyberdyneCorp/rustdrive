//! A run's log: WIT `log` calls and the lines of WASI stdout and stderr, at most
//! [`MAX_LOG_BYTES`] per run as the lines travel in the report. Each line costs its message as
//! JSON text plus [`LINE_OVERHEAD`], so a flood of empty lines reaches the cap as surely as a
//! flood of long ones. Past the cap one warning line says the log was cut and everything later
//! is dropped.

use rustdrive_hooks_protocol::WireLog;

/// Most bytes of log lines per run, each counted by [`line_cost`].
pub const MAX_LOG_BYTES: usize = 64 * 1024;
/// What a line costs beyond its message: at least the JSON around it in the report
/// (`{"level":4,"message":},` is 23 bytes).
pub const LINE_OVERHEAD: usize = 32;
/// The level of a line written to stdout or stderr (info).
pub const STDIO_LEVEL: u8 = 2;
/// The highest level (error); higher levels are lowered to it.
pub const MAX_LEVEL: u8 = 4;
/// The line that ends a log cut at the cap.
pub const TRUNCATED: &str = "the run's log reached 64 KiB; later lines were dropped";

/// Which WASI output stream a write came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stdio {
    Stdout,
    Stderr,
}

/// What a line with `message` counts toward [`MAX_LOG_BYTES`]: the message as a JSON string
/// (escapes included) plus [`LINE_OVERHEAD`].
pub fn line_cost(message: &str) -> usize {
    let escaped = serde_json::to_string(message).map_or(usize::MAX, |s| s.len());
    escaped.saturating_add(LINE_OVERHEAD)
}

/// The log of one run.
#[derive(Debug, Default)]
pub struct LogBuffer {
    lines: Vec<WireLog>,
    bytes: usize,
    truncated: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl LogBuffer {
    /// Adds one line at `level`.
    pub fn push(&mut self, level: u8, message: &str) {
        if self.truncated {
            return;
        }
        let cost = line_cost(message);
        if self.bytes.saturating_add(cost) > MAX_LOG_BYTES {
            self.truncated = true;
            self.lines.push(WireLog {
                level: 3,
                message: TRUNCATED.to_owned(),
            });
            return;
        }
        self.bytes += cost;
        self.lines.push(WireLog {
            level: level.min(MAX_LEVEL),
            message: message.to_owned(),
        });
    }

    /// Adds bytes written to `stream`; each complete line becomes a log line.
    pub fn write(&mut self, stream: Stdio, data: &[u8]) {
        if self.truncated {
            return;
        }
        let mut pending = std::mem::take(self.pending(stream));
        pending.extend_from_slice(data);
        let mut start = 0;
        while let Some(end) = pending[start..].iter().position(|&b| b == b'\n') {
            self.push_bytes(&pending[start..start + end]);
            if self.truncated {
                return;
            }
            start += end + 1;
        }
        pending.drain(..start);
        if pending.len() > MAX_LOG_BYTES {
            self.push_bytes(&pending);
            pending.clear();
        }
        *self.pending(stream) = pending;
    }

    /// The lines, with any unterminated output last.
    pub fn finish(mut self) -> Vec<WireLog> {
        for stream in [Stdio::Stdout, Stdio::Stderr] {
            let rest = std::mem::take(self.pending(stream));
            if !rest.is_empty() {
                self.push_bytes(&rest);
            }
        }
        self.lines
    }

    fn push_bytes(&mut self, line: &[u8]) {
        let line = String::from_utf8_lossy(line);
        self.push(STDIO_LEVEL, line.trim_end_matches('\r'));
    }

    fn pending(&mut self, stream: Stdio) -> &mut Vec<u8> {
        match stream {
            Stdio::Stdout => &mut self.stdout,
            Stdio::Stderr => &mut self.stderr,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_becomes_lines_and_levels_are_bounded() {
        let mut log = LogBuffer::default();
        log.push(9, "loud");
        log.write(Stdio::Stdout, b"one\r\ntw");
        log.write(Stdio::Stderr, b"err\n");
        log.write(Stdio::Stdout, b"o\nrest");
        let lines = log.finish();
        let text: Vec<(u8, &str)> = lines
            .iter()
            .map(|l| (l.level, l.message.as_str()))
            .collect();
        assert_eq!(
            text,
            vec![(4, "loud"), (2, "one"), (2, "err"), (2, "two"), (2, "rest")]
        );
    }

    #[test]
    fn the_log_is_cut_at_the_cap() {
        let mut log = LogBuffer::default();
        let line = "x".repeat(1000);
        for _ in 0..100 {
            log.push(2, &line);
            log.write(Stdio::Stdout, format!("{line}\n").as_bytes());
        }
        let lines = log.finish();
        assert_within_the_cap(&lines);
        assert_eq!(lines.last().unwrap().message, TRUNCATED);
        assert_eq!(lines.len(), 64, "63 lines of 1,000 bytes, then the cut");
    }

    /// The lines as the report carries them fit the cap, the cut line aside.
    fn assert_within_the_cap(lines: &[WireLog]) {
        let wire = serde_json::to_vec(lines).unwrap().len();
        assert!(wire <= MAX_LOG_BYTES + line_cost(TRUNCATED), "{wire} bytes");
    }

    #[test]
    fn a_flood_of_empty_lines_reaches_the_cap() {
        let mut log = LogBuffer::default();
        for _ in 0..1_000_000 {
            log.push(2, "");
        }
        log.write(Stdio::Stdout, &vec![b'\n'; 1_000_000]);
        let lines = log.finish();
        assert_within_the_cap(&lines);
        assert_eq!(lines.last().unwrap().message, TRUNCATED);
        assert_eq!(lines.len(), MAX_LOG_BYTES / line_cost("") + 1);

        let mut log = LogBuffer::default();
        log.write(Stdio::Stderr, &vec![b'\n'; 1_000_000]);
        let lines = log.finish();
        assert_within_the_cap(&lines);
        assert_eq!(lines.last().unwrap().message, TRUNCATED);
    }

    #[test]
    fn escapes_count_toward_the_cap() {
        let mut log = LogBuffer::default();
        let controls = "\u{1}".repeat(1000);
        for _ in 0..100 {
            log.push(2, &controls);
        }
        let lines = log.finish();
        assert_within_the_cap(&lines);
        assert_eq!(lines.len(), MAX_LOG_BYTES / line_cost(&controls) + 1);
    }

    #[test]
    fn a_line_without_an_end_is_bounded() {
        let mut log = LogBuffer::default();
        log.write(Stdio::Stdout, &vec![b'y'; MAX_LOG_BYTES + 1]);
        let lines = log.finish();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].message, TRUNCATED);
    }
}
