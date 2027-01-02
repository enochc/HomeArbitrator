//! The app's own log, kept small so it can be read on the device (More >
//! App log). Everything still goes where it always went, the terminal or
//! logcat; this keeps a copy of the last few hundred lines.
//!
//! All of it is in memory. Warnings and errors are also written to a file in
//! the app's settings folder, so a problem from before a restart can still be
//! read. On Android the background services write theirs to a second file
//! (AppLog.kt), in the same format: time in ms, level, source and text, with
//! tabs between them.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use log::{Level, LevelFilter, Log, Metadata, Record};

/// Lines kept for each of: problems, and everything else. Apart, so a busy
/// hour can't push out the error someone is looking for.
const KEPT: usize = 200;
/// Longer texts are cut.
const MAX_TEXT: usize = 400;
/// At this size the file is cut back to what is in memory.
const MAX_FILE: u64 = 64 * 1024;
const APP_FILE: &str = "log-app.txt";
/// Written by AppLog.kt.
const PHONE_FILE: &str = "log-phone.txt";

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// Unix time in milliseconds, of the last time it happened.
    pub at_ms: i64,
    pub level: Level,
    pub source: String,
    pub text: String,
    /// How many times in a row.
    pub times: u32,
}

impl Line {
    fn new(at_ms: i64, level: Level, source: &str, text: &str) -> Line {
        let clean = |s: &str| s.chars().map(|c| if c.is_control() { ' ' } else { c }).take(MAX_TEXT).collect::<String>().trim().to_string();
        Line { at_ms, level, source: clean(source), text: clean(text), times: 1 }
    }

    pub fn problem(&self) -> bool {
        self.level <= Level::Warn
    }

    fn write(&self) -> String {
        format!("{}\t{}\t{}\t{}\n", self.at_ms, self.level, self.source, self.text)
    }

    fn read(line: &str) -> Option<Line> {
        let mut parts = line.splitn(4, '\t');
        let (at, level, source, text) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        Some(Line::new(at.parse().ok()?, level.parse().ok()?, source, text))
    }

    fn repeats(&self, other: &Line) -> bool {
        self.level == other.level && self.source == other.source && self.text == other.text
    }
}

/// Add a line; the same one again only counts up.
fn push(lines: &mut VecDeque<Line>, line: Line) {
    if let Some(last) = lines.back_mut().filter(|l| l.repeats(&line)) {
        last.at_ms = last.at_ms.max(line.at_ms);
        last.times += line.times;
        return;
    }
    if lines.len() == KEPT {
        lines.pop_front();
    }
    lines.push_back(line);
}

fn read_file(path: &Path) -> VecDeque<Line> {
    let mut out = VecDeque::new();
    // Not `read_to_string`: a write cut short can leave half a character.
    if let Ok(bytes) = std::fs::read(path) {
        String::from_utf8_lossy(&bytes).lines().filter_map(Line::read).for_each(|l| push(&mut out, l));
    }
    out
}

/// Nothing in here may log: it runs inside the logger.
struct Kept {
    problems: VecDeque<Line>,
    rest: VecDeque<Line>,
    dir: Option<PathBuf>,
}

impl Kept {
    const fn new() -> Kept {
        Kept { problems: VecDeque::new(), rest: VecDeque::new(), dir: None }
    }

    fn add(&mut self, line: Line) {
        if !line.problem() {
            push(&mut self.rest, line);
            return;
        }
        let text = line.write();
        push(&mut self.problems, line);
        if let Some(dir) = &self.dir {
            let _ = self.append(&dir.join(APP_FILE), &text);
        }
    }

    fn append(&self, path: &Path, text: &str) -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
        file.write_all(text.as_bytes())?;
        if file.metadata()?.len() > MAX_FILE {
            drop(file);
            self.rewrite(path)?;
        }
        Ok(())
    }

    /// The newest lines, up to half the file's limit, so this stays rare.
    fn rewrite(&self, path: &Path) -> std::io::Result<()> {
        let mut size = 0;
        let mut lines: Vec<String> = self.problems.iter().rev().map(Line::write).take_while(|l| {
            size += l.len() as u64;
            size <= MAX_FILE / 2
        }).collect();
        lines.reverse();
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, lines.concat())?;
        std::fs::rename(&tmp, path)
    }

    fn keep_in(&mut self, dir: PathBuf) {
        if self.dir.is_some() || std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let path = dir.join(APP_FILE);
        let early = std::mem::replace(&mut self.problems, read_file(&path));
        self.dir = Some(dir);
        early.into_iter().for_each(|l| self.add(l));
    }

    /// Newest first.
    fn lines(&self, everything: bool) -> Vec<Line> {
        let mut all: Vec<Line> = self.problems.iter().cloned().collect();
        if let Some(dir) = &self.dir {
            all.extend(read_file(&dir.join(PHONE_FILE)));
        }
        if everything {
            all.extend(self.rest.iter().cloned());
        }
        all.sort_by_key(|l| std::cmp::Reverse(l.at_ms));
        all
    }

    fn clear(&mut self) {
        self.problems.clear();
        self.rest.clear();
        if let Some(dir) = &self.dir {
            let _ = std::fs::remove_file(dir.join(APP_FILE));
            let _ = std::fs::remove_file(dir.join(PHONE_FILE));
        }
    }
}

static KEPT_LINES: Mutex<Kept> = Mutex::new(Kept::new());

fn kept() -> MutexGuard<'static, Kept> {
    KEPT_LINES.lock().unwrap_or_else(|p| p.into_inner())
}

struct Keeper(Box<dyn Log>);

/// The app's own news, and only the problems of the libraries it uses.
fn wanted(meta: &Metadata) -> bool {
    meta.level() <= if meta.target().starts_with("arbitrator") { Level::Info } else { Level::Warn }
}

impl Log for Keeper {
    fn enabled(&self, meta: &Metadata) -> bool {
        wanted(meta) || self.0.enabled(meta)
    }

    fn log(&self, record: &Record) {
        self.0.log(record);
        if wanted(record.metadata()) {
            let source = record.target().trim_start_matches("arbitrator_app::");
            kept().add(Line::new(now_ms(), record.level(), source, &record.args().to_string()));
        }
    }

    fn flush(&self) {
        self.0.flush();
    }
}

/// Keep what is logged, and pass it on to `inner`, which takes lines up to
/// `level`. Also logs a crash, which would otherwise leave no trace.
pub fn install(inner: Box<dyn Log>, level: LevelFilter) {
    // Android can start the app twice in one process.
    if log::set_boxed_logger(Box::new(Keeper(inner))).is_err() {
        return;
    }
    log::set_max_level(level.max(LevelFilter::Info));
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!(target: "arbitrator_app::app", "crashed: {info}");
        before(info);
    }));
}

/// Keep problems in this folder from now on, and read the ones from before.
pub fn keep_in(dir: PathBuf) {
    kept().keep_in(dir);
}

/// What was kept, newest first: the problems, or everything.
pub fn lines(everything: bool) -> Vec<Line> {
    kept().lines(everything)
}

pub fn clear() {
    kept().clear();
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// "2:05:09 PM", with the date in front when that isn't today.
pub fn time_text(at_ms: i64, now_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    let local = |ms| Local.timestamp_millis_opt(ms).single();
    let Some((at, now)) = local(at_ms).zip(local(now_ms)) else { return String::new() };
    let same_day = at.date_naive() == now.date_naive();
    at.format(if same_day { "%-I:%M:%S %p" } else { "%b %-d, %-I:%M:%S %p" }).to_string()
}

/// The lines as text to paste somewhere, each with its date.
pub fn as_text(lines: &[Line]) -> String {
    lines
        .iter()
        .map(|l| {
            let times = if l.times > 1 { format!(" ({} times)", l.times) } else { String::new() };
            format!("{} {} {}: {}{times}\n", time_text(l.at_ms, 0), l.level, l.source, l.text)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arb-log-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn texts(k: &Kept, everything: bool) -> Vec<String> {
        k.lines(everything).into_iter().map(|l| l.text).collect()
    }

    #[test]
    fn problems_outlive_a_restart_and_the_rest_does_not() {
        let dir = folder("restart");
        let mut k = Kept::new();
        k.add(Line::new(1, Level::Warn, "secrets", "before the folder is known"));
        k.keep_in(dir.clone());
        k.add(Line::new(2, Level::Info, "worker", "fine"));
        k.add(Line::new(3, Level::Error, "worker", "line one\nline\ttwo"));
        assert_eq!(texts(&k, true), ["line one line two", "fine", "before the folder is known"]);
        assert_eq!(texts(&k, false), ["line one line two", "before the folder is known"]);

        // What the phone's services wrote, and a line cut short.
        std::fs::write(dir.join(PHONE_FILE), "2\tWARN\tMotionWatcher\tmotion report failed\n4\tWA").unwrap();
        let mut k = Kept::new();
        k.keep_in(dir.clone());
        assert_eq!(texts(&k, true), ["line one line two", "motion report failed", "before the folder is known"]);

        k.clear();
        assert!(k.lines(true).is_empty());
        let mut k = Kept::new();
        k.keep_in(dir.clone());
        assert!(k.lines(true).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stays_small() {
        let dir = folder("small");
        let mut k = Kept::new();
        k.keep_in(dir.clone());
        k.add(Line::new(0, Level::Warn, "worker", "the one that matters"));
        for i in 0..1000 {
            k.add(Line::new(i, Level::Info, "worker", &format!("news {i}")));
        }
        assert_eq!(k.rest.len(), KEPT);
        assert_eq!(texts(&k, false), ["the one that matters"]);

        for i in 0..1000 {
            k.add(Line::new(i, Level::Warn, "worker", &format!("{i} {}", "x".repeat(2 * MAX_TEXT))));
            assert!(std::fs::metadata(dir.join(APP_FILE)).unwrap().len() <= MAX_FILE);
        }
        assert_eq!(k.problems.len(), KEPT);
        assert!(k.problems.back().unwrap().text.starts_with("999 "));
        let mut again = Kept::new();
        again.keep_in(dir.clone());
        assert!(again.problems.back().unwrap().text.starts_with("999 "));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_same_again_counts_up() {
        let mut k = Kept::new();
        for at in [1, 2, 3] {
            k.add(Line::new(at, Level::Warn, "worker", "network"));
        }
        let lines = k.lines(false);
        assert_eq!((lines.len(), lines[0].times, lines[0].at_ms), (1, 3, 3));
        assert!(as_text(&lines).ends_with("WARN worker: network (3 times)\n"));
    }

    #[test]
    fn libraries_only_report_problems() {
        let meta = |target: &'static str, level| Metadata::builder().target(target).level(level).build();
        assert!(wanted(&meta("arbitrator_app::worker", Level::Info)));
        assert!(!wanted(&meta("arbitrator_app::worker", Level::Debug)));
        assert!(!wanted(&meta("whisper_rs", Level::Info)));
        assert!(wanted(&meta("whisper_rs", Level::Error)));
    }

    #[test]
    fn says_the_date_only_when_it_is_another_day() {
        let now = now_ms();
        assert!(!time_text(now, now).contains(','));
        assert!(time_text(now - 3 * 86_400_000, now).contains(','));
    }
}
