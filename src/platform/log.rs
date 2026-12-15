use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::OnceLock;

use crate::platform::clock::Clock;

/// Anything that holds the single supervisor loop longer than this is logged.
/// The loop is serial, so one slow phase delays every other caller; the 30 s
/// management deadline then shows up as a 504 far from the real cause.
const SLOW_LOOP_MS: u64 = 100;

/// One message's byte budget in a log line. A longer message is cut on a UTF-8
/// boundary and marked with the number of bytes dropped; the log source keeps
/// reading (ADR-0022).
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024;

/// Bound for one physical log line before the writer sees it. The reactor and
/// the thread reader both use this, so the two paths cannot disagree.
pub const MAX_LINE_BYTES: usize = 64 * 1024;

/// Log a loop phase that ran past [`SLOW_LOOP_MS`]. Shared by the compose loop
/// and the supervisor so the threshold has one home.
pub fn note_slow(what: &str, started: std::time::Instant) {
    let elapsed = started.elapsed();
    if elapsed >= std::time::Duration::from_millis(SLOW_LOOP_MS) {
        warn!("{} held the loop for {:?}", what, elapsed);
    }
}

/// A log line's severity. Ordered from most to least severe, so the write side
/// keeps a record when `level <= threshold`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl Level {
    /// Every level, most severe first. Used by the config parser's error text.
    pub const ALL: [Level; 5] = [
        Level::Error,
        Level::Warn,
        Level::Info,
        Level::Debug,
        Level::Trace,
    ];

    /// The fixed five-byte column: `ERROR` / `WARN ` / `INFO ` / `DEBUG` /
    /// `TRACE`. The trailing space is part of the contract, not cosmetic.
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN ",
            Level::Info => "INFO ",
            Level::Debug => "DEBUG",
            Level::Trace => "TRACE",
        }
    }

    /// Parse a configured level. Case-insensitive, exact five names; `None`
    /// lets the settings parser report the key and line number.
    pub fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().as_str() {
            "error" => Some(Level::Error),
            "warn" => Some(Level::Warn),
            "info" => Some(Level::Info),
            "debug" => Some(Level::Debug),
            "trace" => Some(Level::Trace),
            _ => None,
        }
    }
}

/// 时间戳列的固定长度：`YYYY-MM-DDTHH:MM:SS.mmmZ`。
const STAMP_LEN: usize = 24;

/// 级别列的固定长度（见 `Level::as_str`）。
const LEVEL_LEN: usize = 5;

/// 来源列的起始偏移，紧接在 `<时间> <级别> ` 之后。固定列宽只在这里相加。
const SOURCE_OFFSET: usize = STAMP_LEN + 1 + LEVEL_LEN + 1;

/// 把新格式行拆成四列：`<时间> <级别> <来源> <消息>`（ADR-0022）。
/// 读侧只要列宽时走这里，不要再自己推导偏移。
pub fn split_line(line: &str) -> Option<(&str, Level, &str, &str)> {
    let (stamp, level, rest) = head_fields(line)?;
    let (source, message) = rest.split_once(' ')?;
    Some((stamp, level, source, message))
}

/// `<时间> <级别> ` 头部与行尾剩余部分。只有这个函数读固定列的偏移；
/// [`split_line`] 与 [`parse_level`] 都建在它上面。
fn head_fields(line: &str) -> Option<(&str, Level, &str)> {
    let bytes = line.as_bytes();
    if bytes.len() < SOURCE_OFFSET || !valid_stamp(&bytes[..STAMP_LEN]) {
        return None;
    }
    if bytes[STAMP_LEN] != b' ' || bytes[SOURCE_OFFSET - 1] != b' ' {
        return None;
    }
    // 先验证级别列是 UTF-8 再切片：旧格式行可能把多字节字符跨在这些字节偏移上。
    let level = std::str::from_utf8(&bytes[STAMP_LEN + 1..SOURCE_OFFSET - 1]).ok()?;
    // 已验证的前缀都是 ASCII，所以 `SOURCE_OFFSET` 一定是字符边界。
    Some((
        &line[..STAMP_LEN],
        Level::parse(level.trim())?,
        &line[SOURCE_OFFSET..],
    ))
}

/// 读新格式行的级别列。旧格式（无级别）返回 `None`，读侧必须原样放行。
pub fn parse_level(line: &str) -> Option<Level> {
    head_fields(line).map(|(_, level, _)| level)
}

/// The timestamp column of a new-format line, byte-comparable in time order
/// (RFC3339 UTC with a fixed width). `None` for an old-format line.
pub fn timestamp(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    if bytes.len() >= STAMP_LEN && valid_stamp(&bytes[..STAMP_LEN]) {
        // The validated prefix is ASCII, so byte STAMP_LEN is a char boundary.
        Some(&line[..STAMP_LEN])
    } else {
        None
    }
}

fn valid_stamp(bytes: &[u8]) -> bool {
    if bytes.len() != STAMP_LEN {
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        let expected = match index {
            4 | 7 => b'-',
            10 => b'T',
            13 | 16 => b':',
            19 => b'.',
            23 => b'Z',
            _ => {
                if !byte.is_ascii_digit() {
                    return false;
                }
                continue;
            }
        };
        if *byte != expected {
            return false;
        }
    }
    true
}

/// Whether a line passes a display threshold. The one place the read side
/// compares levels: an old-format line has no level and always passes
/// (ADR-0022).
pub fn keep(line: &str, threshold: Level) -> bool {
    parse_level(line).is_none_or(|level| level <= threshold)
}

/// Keep the lines at or above `threshold`.
pub fn filter_text(text: &str, threshold: Level) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        if keep(line, threshold) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Rotation threshold used when a caller does not have a configured limit
/// (unit tests and the generated sample defaults).
#[cfg(test)]
pub const DEFAULT_LIMIT: u64 = 64 * 1024;

/// The low-level file writer. It stays "dumb": one call writes one line and
/// rotates when needed. Formatting, filtering and truncation live in
/// [`LogWriter`] above it (ADR-0022).
pub struct LogSink {
    path: PathBuf,
    file: Option<File>,
    size: u64,
    limit: u64,
    rotations: usize,
    enabled: bool,
}

impl LogSink {
    /// Open a sink using the limits derived once at the composition root.
    pub fn open(
        dir: &Path,
        id: &str,
        limits: &crate::platform::limits::Limits,
    ) -> io::Result<Self> {
        Self::open_with(
            dir,
            id,
            limits.log_max_bytes,
            limits.log_rotations,
            limits.log_enabled && limits.log_to_file,
        )
    }

    pub fn open_with(
        dir: &Path,
        id: &str,
        limit: u64,
        rotations: usize,
        enabled: bool,
    ) -> io::Result<Self> {
        if !enabled {
            return Ok(LogSink {
                path: dir.join(format!("{}.log", id)),
                file: None,
                size: 0,
                limit,
                rotations,
                enabled: false,
            });
        }
        fs::create_dir_all(dir)?;
        let path = dir.join(format!("{}.log", id));
        let mut sink = LogSink {
            path,
            file: None,
            size: 0,
            limit,
            rotations: rotations.max(1),
            enabled: true,
        };
        let existing = fs::metadata(&sink.path).map(|meta| meta.len()).unwrap_or(0);
        if existing > sink.limit {
            sink.rotate()?;
        }
        sink.file = Some(open_append(&sink.path)?);
        sink.size = fs::metadata(&sink.path).map(|meta| meta.len()).unwrap_or(0);
        Ok(sink)
    }

    pub fn line(&mut self, line: &str) -> io::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        let mut bytes = line.as_bytes().to_vec();
        if !bytes.ends_with(b"\n") {
            bytes.push(b'\n');
        }
        if self.size.saturating_add(bytes.len() as u64) > self.limit {
            self.rotate()?;
        }
        if let Some(file) = self.file.as_mut() {
            file.write_all(&bytes)?;
            file.flush()?;
        }
        self.size = self.size.saturating_add(bytes.len() as u64);
        Ok(())
    }

    /// Truncate this sink's file and drop every rotated sibling, then reopen so
    /// the next line lands in a fresh file. The handle is closed first: on
    /// Windows, deleting a file this process still holds open leaves the write
    /// side appending to an invisible file (#262).
    pub fn reset(&mut self) -> io::Result<usize> {
        self.file.take();
        let mut removed = 0;
        for number in 1..self.rotations {
            removed += remove_if_exists(&rotated(&self.path, number))?;
        }
        removed += remove_if_exists(&self.path)?;
        self.size = 0;
        if self.enabled {
            self.file = Some(open_append(&self.path)?);
        }
        Ok(removed)
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.file.take();
        let newest = self.path.clone();
        if self.rotations <= 1 {
            let _ = fs::remove_file(&newest);
            self.file = Some(open_append(&newest)?);
            self.size = 0;
            return Ok(());
        }
        let oldest = rotated(&newest, self.rotations - 1);
        match fs::remove_file(&oldest) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        for number in (1..self.rotations - 1).rev() {
            let from = rotated(&newest, number);
            if from.exists() {
                fs::rename(from, rotated(&newest, number + 1))?;
            }
        }
        if newest.exists() {
            fs::rename(&newest, rotated(&newest, 1))?;
        }
        self.file = Some(open_append(&newest)?);
        self.size = 0;
        Ok(())
    }
}

/// One writer per file: the sink plus the line contract (ADR-0022).
///
/// `source` is an opaque label the platform does not interpret (`svcd`,
/// `plugin:<id>`, `hook:<id>`, `stats`). `enabled` is the master switch; a
/// disabled writer writes neither the file nor stderr.
pub struct LogWriter {
    sink: LogSink,
    source: String,
    level: Level,
    enabled: bool,
    stderr: bool,
    clock: Clock,
}

impl LogWriter {
    /// Open the log for one source. A disabled master switch or
    /// `log_to_file = off` means no file is created; an open failure is
    /// returned so the caller can explain it once.
    pub fn open(
        dir: &Path,
        id: &str,
        source: &str,
        limits: &crate::platform::limits::Limits,
        clock: Clock,
        stderr: bool,
    ) -> io::Result<Self> {
        Ok(LogWriter {
            sink: LogSink::open(dir, id, limits)?,
            source: source.to_string(),
            level: limits.log_level,
            enabled: limits.log_enabled,
            stderr,
            clock,
        })
    }

    /// Clear this writer's files (current plus rotations). The writer object
    /// stays the same, so a thread that already holds it keeps writing into the
    /// new file.
    pub fn reset(&mut self) -> io::Result<usize> {
        self.sink.reset()
    }

    /// Format, filter and truncate one record, then hand it to the sink.
    pub fn record(&mut self, level: Level, message: &str) -> io::Result<()> {
        if !self.enabled || level > self.level {
            return Ok(());
        }
        let line = format_line(self.clock.epoch_ms(), level, &self.source, message);
        if self.stderr {
            eprintln!("{}", line);
        }
        self.sink.line(&line)
    }
}

fn rotated(path: &Path, number: usize) -> PathBuf {
    PathBuf::from(format!("{}.{}", path.display(), number))
}

fn open_append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o640);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o640))?;
        set_group(path);
    }
    Ok(file)
}

#[cfg(unix)]
fn set_group(path: &Path) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    // Best effort: the service account/group is created by the installer; a
    // development tree may not have it. The mode is already 0640.
    let Ok(name) = CString::new("svcd") else {
        return;
    };
    // SAFETY: The handle comes from the process-wide log sink and is only used while that sink is alive.
    let group = unsafe { libc::getgrnam(name.as_ptr()) };
    if group.is_null() {
        return;
    }
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    // SAFETY: The handle comes from the process-wide log sink and is only used while that sink is alive.
    unsafe {
        libc::chown(path.as_ptr(), 0, (*group).gr_gid);
    }
}

/// `<RFC3339 UTC milliseconds> <LEVEL> <source> <message>`.
///
/// CR/LF become a literal backslash-n so one line is always one record; the
/// message is cut at [`MAX_MESSAGE_BYTES`] on a UTF-8 boundary with the dropped
/// byte count appended.
pub fn format_line(epoch_ms: u64, level: Level, source: &str, message: &str) -> String {
    let escaped = message.replace(['\r', '\n'], "\\n");
    let body = truncate_message(&escaped);
    format!("{} {} {} {}", stamp(epoch_ms), level.as_str(), source, body)
}

fn truncate_message(message: &str) -> std::borrow::Cow<'_, str> {
    if message.len() <= MAX_MESSAGE_BYTES {
        return std::borrow::Cow::Borrowed(message);
    }
    let mut end = MAX_MESSAGE_BYTES;
    while end > 0 && !message.is_char_boundary(end) {
        end -= 1;
    }
    let dropped = message.len() - end;
    std::borrow::Cow::Owned(format!("{}…(truncated {} bytes)", &message[..end], dropped))
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` from epoch milliseconds.
fn stamp(epoch_ms: u64) -> String {
    crate::platform::clock::iso8601(epoch_ms)
}

/// The composition root's clock, kept here for writers created after
/// `init_svcd` (service and hook pipes). Tests install a fixed clock through
/// [`init_svcd`] too.
static LOG_CLOCK: OnceLock<Clock> = OnceLock::new();
static SVCD_LOG: OnceLock<Mutex<LogWriter>> = OnceLock::new();

/// The clock every log line uses. Before the composition root installs one,
/// this is a live clock; that only happens on early error paths.
pub fn clock() -> Clock {
    LOG_CLOCK.get().copied().unwrap_or_else(Clock::boot)
}

/// Open the daemon's own `svcd.log`. Failure is reported by the caller; the
/// rest of the daemon still works with stderr only.
pub fn init_svcd(
    limits: &crate::platform::limits::Limits,
    dir: &Path,
    clock: Clock,
) -> io::Result<()> {
    let _ = LOG_CLOCK.set(clock);
    let writer = match LogWriter::open(dir, "svcd", "svcd", limits, clock, true) {
        Ok(writer) => writer,
        Err(error) => {
            // A broken log directory must not silence stderr: install a
            // file-disabled writer, then report the open failure once.
            let sink = LogSink::open_with(
                dir,
                "svcd",
                limits.log_max_bytes,
                limits.log_rotations,
                false,
            )?;
            let writer = LogWriter {
                sink,
                source: "svcd".to_string(),
                level: limits.log_level,
                enabled: limits.log_enabled,
                stderr: true,
                clock,
            };
            let _ = SVCD_LOG.set(Mutex::new(writer));
            return Err(error);
        }
    };
    let _ = SVCD_LOG.set(Mutex::new(writer));
    Ok(())
}

/// Record one daemon line. Before `init_svcd` this falls back to stderr only,
/// with the default level; that is an early-error path, not a second writer.
pub fn record(level: Level, message: &str) {
    if let Some(log) = SVCD_LOG.get() {
        if let Ok(mut log) = log.lock() {
            let _ = log.record(level, message);
        }
        return;
    }
    eprintln!(
        "{}",
        format_line(clock().epoch_ms(), level, "svcd", message)
    );
}

/// Truncate the daemon's own `svcd.log` (and its rotations) through the writer
/// that holds the handle. Returns how many files were removed.
pub fn reset_svcd() -> io::Result<usize> {
    match SVCD_LOG.get().and_then(|log| log.lock().ok()) {
        Some(mut writer) => writer.reset(),
        // No writer yet (an early error path) or a poisoned lock: there is
        // nothing this process is writing to.
        None => Ok(0),
    }
}

/// Append one already-formatted line to a plugin log (#262). Used for the
/// "logs cleared" audit line, which has to land in the file the clear just
/// recreated; the running slot keeps its own writer and both append.
pub fn append_plugin_line(
    dir: &Path,
    id: &str,
    limits: &crate::platform::limits::Limits,
    level: Level,
    message: &str,
) -> io::Result<()> {
    let mut sink = LogSink::open(dir, id, limits)?;
    sink.line(&format_line(clock().epoch_ms(), level, "svcd", message))
}

/// Delete `<base>.log` and its rotated siblings where no writer is reachable:
/// a stopped plugin, or the hooks log whose writer lives only for the duration
/// of one hook run.
pub fn remove_log_files(dir: &Path, base: &str, rotations: usize) -> io::Result<usize> {
    let path = dir.join(format!("{}.log", base));
    let mut removed = 0;
    for number in 1..rotations.max(1) {
        removed += remove_if_exists(&rotated(&path, number))?;
    }
    removed += remove_if_exists(&path)?;
    Ok(removed)
}

fn remove_if_exists(path: &Path) -> io::Result<usize> {
    match fs::remove_file(path) {
        Ok(()) => Ok(1),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    }
}

/// Return the last `lines` lines of `path`, each terminated by a newline.
///
/// Both `svc logs` and `GET /api/v1/logs/{id}` project the file this way, so a
/// tail is defined once instead of being re-implemented by each caller. The
/// file is read backwards in chunks; a 64 KiB log is never copied wholesale.
pub fn tail(path: &Path, lines: usize) -> io::Result<String> {
    if lines == 0 {
        return Ok(String::new());
    }
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    if length == 0 {
        return Ok(String::new());
    }
    let mut buffer = Vec::new();
    let mut position = length;
    let mut newlines = 0usize;
    const CHUNK: u64 = 4096;
    while position > 0 && newlines <= lines {
        let start = position.saturating_sub(CHUNK);
        file.seek(SeekFrom::Start(start))?;
        let mut chunk = vec![0u8; (position - start) as usize];
        file.read_exact(&mut chunk)?;
        newlines += chunk.iter().filter(|byte| **byte == b'\n').count();
        chunk.extend_from_slice(&buffer);
        buffer = chunk;
        position = start;
    }
    let text = String::from_utf8_lossy(&buffer);
    let mut selected: Vec<&str> = text.lines().rev().take(lines).collect();
    selected.reverse();
    let mut out = String::new();
    for line in selected {
        out.push_str(line);
        out.push('\n');
    }
    Ok(out)
}

/// The ceiling every log tail shares: the CLI `--lines`, the HTTP `lines`
/// query and the control method `svc.logs` all clamp to it (#430). One
/// capability must not carry two ceilings.
pub const MAX_TAIL_LINES: usize = 2000;

/// The file one log source writes: `<base>.log`. `base` is the writer's name;
/// mapping an application concept to a base is the caller's job, because
/// `platform` must not know domain nouns (architecture §2).
pub fn log_file(logs_dir: &Path, base: &str) -> PathBuf {
    logs_dir.join(format!("{}.log", base))
}

/// The tail `svc logs`, `svcd.logs` and `GET /api/v1/logs/{id}` project.
///
/// `base == None` merges every `*.log` in `logs_dir`; otherwise it reads
/// `<base>.log`. The file naming lives here for the same reason as
/// [`remove_log_files`]: the writers and every reader must agree on one file
/// per source.
pub fn tail_log(
    logs_dir: &Path,
    base: Option<&str>,
    lines: usize,
    level: Option<Level>,
) -> io::Result<String> {
    let Some(base) = base else {
        return merged_tail(logs_dir, lines, level);
    };
    let tail = tail(&log_file(logs_dir, base), lines)?;
    Ok(match level {
        Some(threshold) => filter_text(&tail, threshold),
        None => tail,
    })
}

/// Merge every `*.log` in `logs_dir` by the timestamp column. A per-file tail
/// is taken first: a line older than the requested window in its own file
/// cannot be in the global window either. Old-format lines have no time column
/// and sort before timestamped ones, in file order.
pub fn merged_tail(logs_dir: &Path, lines: usize, level: Option<Level>) -> io::Result<String> {
    if lines == 0 {
        return Ok(String::new());
    }
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(logs_dir)? {
        let path = entry?.path();
        if path.extension().and_then(|extension| extension.to_str()) == Some("log") {
            paths.push(path);
        }
    }
    merged_tail_files(&paths, lines, level)
}

/// Merge a specific set of log files by timestamp, keeping the newest `lines`
/// lines in total. Missing or unreadable files are skipped, matching
/// [`merged_tail`]; an empty path set yields an empty string.
pub fn merged_tail_files(
    paths: &[PathBuf],
    lines: usize,
    level: Option<Level>,
) -> io::Result<String> {
    if lines == 0 {
        return Ok(String::new());
    }
    let mut sorted: Vec<&PathBuf> = paths.iter().collect();
    sorted.sort();
    let mut rows: Vec<(String, usize, String)> = Vec::new();
    for (file_index, path) in sorted.iter().enumerate() {
        let Ok(text) = tail(path, lines) else {
            continue;
        };
        for line in text.lines() {
            if let Some(threshold) = level {
                if !keep(line, threshold) {
                    continue;
                }
            }
            rows.push((
                timestamp(line).unwrap_or("").to_string(),
                file_index,
                line.to_string(),
            ));
        }
    }
    rows.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    let start = rows.len().saturating_sub(lines);
    let mut out = String::new();
    for (_, _, line) in &rows[start..] {
        out.push_str(line);
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::limits;
    use crate::platform::test_support::TempDir;

    fn test_limits(level: Level) -> limits::Limits {
        let mut limits = limits::test_default();
        limits.log_level = level;
        limits.log_max_bytes = DEFAULT_LIMIT;
        limits.log_rotations = 3;
        limits.log_to_file = true;
        limits.log_enabled = true;
        limits
    }

    fn writer(dir: &TempDir, level: Level, source: &str) -> LogWriter {
        LogWriter::open(
            &dir.0,
            "demo",
            source,
            &test_limits(level),
            Clock::fixed(1_700_000_000_123),
            false,
        )
        .expect("open")
    }

    #[test]
    fn writes_a_line_with_a_newline() {
        let dir = TempDir::new();
        let mut sink = LogSink::open_with(&dir.0, "demo", DEFAULT_LIMIT, 3, true).expect("open");
        sink.line("hello").expect("write");
        sink.line("world").expect("write");

        let text = fs::read_to_string(dir.0.join("demo.log")).expect("read");
        assert_eq!(text, "hello\nworld\n");
    }

    #[test]
    fn split_line_reads_the_four_fixed_columns() {
        let line = format_line(1_700_000_000_123, Level::Warn, "stats", "demo calls=1");
        assert_eq!(
            split_line(&line),
            Some((
                "2023-11-14T22:13:20.123Z",
                Level::Warn,
                "stats",
                "demo calls=1"
            ))
        );
        // 旧格式、短行与没有来源列的行都不是完整的新格式行。
        assert_eq!(split_line("old format line"), None);
        assert_eq!(split_line("2023-11-14T22:13:20.123Z INFO "), None);
        assert_eq!(split_line("2023-11-14T22:13:20.123Z INFO"), None);
    }

    #[test]
    fn formats_the_stamp_level_source_and_message() {
        let line = format_line(1_700_000_000_123, Level::Warn, "plugin:demo", "hello");
        assert_eq!(line, "2023-11-14T22:13:20.123Z WARN  plugin:demo hello");
        assert!(format_line(0, Level::Info, "svcd", "x").starts_with("1970-01-01T00:00:00.000Z"));
        assert_eq!(Level::Trace.as_str(), "TRACE");
        for level in Level::ALL {
            assert_eq!(level.as_str().len(), 5);
        }
    }

    #[test]
    fn cr_and_lf_become_one_literal_backslash_n() {
        let line = format_line(0, Level::Info, "svcd", "a\nb\r\nc");
        assert_eq!(line.lines().count(), 1);
        assert!(line.ends_with("a\\nb\\n\\nc"), "{line:?}");
    }

    #[test]
    fn parses_level_names_case_insensitively() {
        assert_eq!(Level::parse("wArN"), Some(Level::Warn));
        assert_eq!(Level::parse("TRACE"), Some(Level::Trace));
        assert_eq!(Level::parse("verbose"), None);
    }

    #[test]
    fn threshold_drops_lower_severities_at_the_write_side() {
        let dir = TempDir::new();
        let mut log = writer(&dir, Level::Warn, "svcd");
        log.record(Level::Info, "quiet").expect("record");
        log.record(Level::Warn, "kept").expect("record");
        log.record(Level::Error, "also kept").expect("record");
        let text = fs::read_to_string(dir.0.join("demo.log")).expect("read");
        assert!(!text.contains("quiet"));
        assert_eq!(text.lines().count(), 2);
        assert!(text
            .lines()
            .next()
            .expect("line")
            .contains(" WARN  svcd kept"));
    }

    #[test]
    fn a_long_message_is_cut_on_a_utf8_boundary_and_marked() {
        let dir = TempDir::new();
        let mut log = writer(&dir, Level::Trace, "plugin:demo");
        log.record(Level::Info, &"日".repeat(3000)).expect("record");
        let text = fs::read_to_string(dir.0.join("demo.log")).expect("read");
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("(truncated 810 bytes)"), "{text:?}");
        assert!(text.ends_with("bytes)\n"));
    }

    #[test]
    fn the_read_side_tolerates_a_multibyte_legacy_line() {
        // Byte 24 falls inside the last 3-byte character; slicing before a
        // boundary check used to panic here.
        let legacy = format!("a{}", "日".repeat(8));
        assert!(legacy.len() > STAMP_LEN);
        assert_eq!(parse_level(&legacy), None);
        assert_eq!(timestamp(&legacy), None);
        assert!(keep(&legacy, Level::Error));
    }

    #[test]
    fn the_read_side_keeps_old_lines_and_filters_by_level() {
        assert!(keep("old format line", Level::Error));
        assert!(keep(
            "2023-11-14T22:13:22.000Z ERROR svcd boom",
            Level::Error
        ));
        assert!(!keep(
            "2023-11-14T22:13:20.000Z INFO  svcd quiet",
            Level::Error
        ));
        assert!(keep(
            "2023-11-14T22:13:20.000Z INFO  svcd quiet",
            Level::Info
        ));
    }

    #[test]
    fn the_message_budget_is_inclusive() {
        let exact = "x".repeat(MAX_MESSAGE_BYTES);
        let line = format_line(0, Level::Info, "svcd", &exact);
        assert!(!line.contains("truncated"));

        let over = format!("{}y", exact);
        let line = format_line(0, Level::Info, "svcd", &over);
        assert!(line.contains("(truncated 1 bytes)"), "{line:?}");
    }

    #[test]
    fn a_disabled_master_switch_writes_no_file_even_above_threshold() {
        let dir = TempDir::new();
        let mut limits = test_limits(Level::Trace);
        limits.log_enabled = false;
        let mut log =
            LogWriter::open(&dir.0, "demo", "svcd", &limits, Clock::fixed(1), true).expect("open");
        log.record(Level::Error, "nothing").expect("record");
        assert!(!dir.0.join("demo.log").exists());
    }

    #[test]
    fn log_to_file_off_still_formats_but_creates_no_file() {
        let dir = TempDir::new();
        let mut limits = test_limits(Level::Info);
        limits.log_to_file = false;
        let mut log =
            LogWriter::open(&dir.0, "demo", "svcd", &limits, Clock::fixed(1), false).expect("open");
        log.record(Level::Info, "stderr only").expect("record");
        assert!(!dir.0.join("demo.log").exists());
    }

    #[test]
    fn tail_returns_the_requested_lines_with_newlines() {
        let dir = TempDir::new();
        let path = dir.0.join("demo.log");
        fs::write(&path, "one\ntwo\nthree\n").expect("write log");

        assert_eq!(tail(&path, 2).expect("tail"), "two\nthree\n");
        assert_eq!(tail(&path, 0).expect("tail"), "");
        assert!(tail(&dir.0.join("missing.log"), 2).is_err());
    }

    #[test]
    fn tail_log_reads_one_file_and_merges_all_of_them() {
        let dir = TempDir::new();
        let alpha = [
            format_line(1_700_000_000_000, Level::Info, "alpha", "one"),
            format_line(1_700_000_002_000, Level::Error, "alpha", "bad"),
        ];
        fs::write(dir.0.join("alpha.log"), alpha.join("\n") + "\n").expect("alpha log");
        fs::write(
            dir.0.join("beta.log"),
            format_line(1_700_000_001_000, Level::Info, "beta", "middle") + "\n",
        )
        .expect("beta log");

        let alpha = tail_log(&dir.0, Some("alpha"), 10, None).expect("alpha tail");
        assert!(alpha.contains("alpha one") && alpha.contains("alpha bad"));
        assert!(!alpha.contains("middle"), "{alpha}");

        // The merged view orders by the timestamp column, not by file name.
        let merged = tail_log(&dir.0, None, 10, None).expect("merged tail");
        let words: Vec<&str> = merged
            .lines()
            .filter_map(|line| line.split_whitespace().last())
            .collect();
        assert_eq!(words, vec!["one", "middle", "bad"]);

        let errors = tail_log(&dir.0, None, 10, Some(Level::Error)).expect("errors");
        assert_eq!(errors.lines().count(), 1, "{errors}");
        assert!(errors.contains("bad"), "{errors}");

        assert!(tail_log(&dir.0, Some("missing"), 10, None).is_err());
        assert_eq!(
            log_file(&dir.0, "svcd"),
            dir.0.join("svcd.log"),
            "svcd keeps its own log file name"
        );
    }

    #[test]
    fn merged_tail_files_sorts_by_time_and_caps_total_lines() {
        let dir = TempDir::new();
        let a = dir.0.join("a.log");
        let b = dir.0.join("b.log");
        fs::write(
            &a,
            "2023-11-14T22:13:20.000Z INFO old\n2023-11-14T22:13:30.000Z INFO a2\n",
        )
        .expect("write a");
        fs::write(
            &b,
            "2023-11-14T22:13:25.000Z INFO b1\n2023-11-14T22:13:35.000Z INFO b2\n",
        )
        .expect("write b");
        let out = merged_tail_files(&[b.clone(), a.clone()], 2, None).expect("merge");
        assert_eq!(
            out,
            "2023-11-14T22:13:30.000Z INFO a2\n2023-11-14T22:13:35.000Z INFO b2\n"
        );
        assert!(merged_tail_files(&[], 5, None).unwrap().is_empty());
    }

    #[test]
    fn rotates_at_the_configured_limit_and_keeps_the_configured_number() {
        let dir = TempDir::new();
        let limit = 1024;
        let mut sink = LogSink::open_with(&dir.0, "demo", limit, 3, true).expect("open");
        let chunk = "x".repeat(600);

        for _ in 0..4 {
            sink.line(&chunk).expect("write");
        }

        assert!(dir.0.join("demo.log").is_file());
        assert!(dir.0.join("demo.log.1").is_file());
        assert!(dir.0.join("demo.log.2").is_file());
        assert!(!dir.0.join("demo.log.3").is_file());
        let current = fs::metadata(dir.0.join("demo.log")).expect("meta").len();
        assert!(current > 0);
        assert!(current <= limit);
    }

    #[test]
    fn reset_drops_rotations_and_reopens_the_same_path() {
        let dir = TempDir::new();
        let mut sink = LogSink::open_with(&dir.0, "demo", 8, 3, true).expect("open");
        sink.line("one").expect("line");
        sink.line("two").expect("line");
        sink.line("three").expect("line");
        assert!(
            dir.0.join("demo.log.1").exists(),
            "the limit forces a rotation"
        );

        let removed = sink.reset().expect("reset");

        assert_eq!(removed, 2, "the current file and its one rotation");
        assert!(!dir.0.join("demo.log.1").exists());
        assert!(dir.0.join("demo.log").is_file(), "reset reopens the path");
        assert_eq!(fs::read_to_string(dir.0.join("demo.log")).unwrap(), "");
        sink.line("after").expect("line");
        assert_eq!(
            fs::read_to_string(dir.0.join("demo.log")).unwrap(),
            "after\n"
        );
    }

    #[test]
    fn disabled_sink_writes_nothing() {
        let dir = TempDir::new();
        let mut sink = LogSink::open_with(&dir.0, "demo", DEFAULT_LIMIT, 3, false).expect("open");
        sink.line("hello").expect("write");
        assert!(!dir.0.join("demo.log").exists());
    }

    #[cfg(unix)]
    #[test]
    fn log_is_group_readable() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new();
        let mut sink = LogSink::open_with(&dir.0, "demo", DEFAULT_LIMIT, 3, true).expect("open");
        sink.line("hello").expect("write");

        let mode = fs::metadata(dir.0.join("demo.log"))
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o640);
    }
}
