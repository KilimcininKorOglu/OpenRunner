//! The log of a serving process: its terminal, which leaves out the lines
//! above the level of the settings and writes the others in their format.

use std::cell::Cell;
use std::io;
use std::rc::Rc;
use std::time::SystemTime;

use openrunner_protocol::timestamp::millisecond_utc;
use serde::Serialize;

use crate::command::Terminal;
use crate::config::{LogFormat, LogLevel};

/// The registration that a line is about. The names are part of a line, so
/// they hold no control character.
#[derive(Clone, Copy, Debug)]
pub struct Source<'a> {
    pub registration: &'a str,
    /// There in the first and the last line of a job.
    pub job: Option<JobEvent<'a>>,
}

impl Source<'_> {
    /// `text` with the registration in front.
    #[must_use]
    pub fn line(&self, text: &str) -> String {
        format!("[{}] {text}", self.registration)
    }
}

/// The start of a job, or its end when there is a result.
#[derive(Clone, Copy, Debug)]
pub struct JobEvent<'a> {
    pub name: &'a str,
    pub result: Option<&'a str>,
}

/// A line of the log as a JSON object.
#[derive(Serialize)]
struct Record<'a> {
    timestamp: String,
    level: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    registration: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    job: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<&'a str>,
    message: &'a str,
}

/// `terminal` without the lines above `level`, each other line in `format`.
/// A plain write is one line of information and a plain error line is an
/// error.
pub struct ServiceLog<T> {
    terminal: T,
    level: Rc<Cell<LogLevel>>,
    format: Rc<Cell<LogFormat>>,
    clock: fn() -> SystemTime,
}

impl<T: Terminal> ServiceLog<T> {
    /// A change of `level` or `format` holds for the lines that come after
    /// it.
    pub fn new(
        terminal: T,
        level: Rc<Cell<LogLevel>>,
        format: Rc<Cell<LogFormat>>,
        clock: fn() -> SystemTime,
    ) -> Self {
        Self {
            terminal,
            level,
            format,
            clock,
        }
    }

    fn put(&mut self, level: LogLevel, source: Option<Source<'_>>, text: &str) -> io::Result<()> {
        if self.level.get() < level {
            return Ok(());
        }
        let line = match (self.format.get(), source) {
            (LogFormat::Json, source) => self.record(level, source, text)?,
            (LogFormat::Text, Some(source)) => source.line(text),
            (LogFormat::Text, None) => text.to_owned(),
        };
        if level <= LogLevel::Warn {
            self.terminal.write_error(&line)
        } else {
            self.terminal.write(&format!("{line}\n"))
        }
    }

    fn record(
        &self,
        level: LogLevel,
        source: Option<Source<'_>>,
        message: &str,
    ) -> io::Result<String> {
        let job = source.and_then(|source| source.job);
        let record = Record {
            timestamp: millisecond_utc((self.clock)()),
            level: level.name(),
            registration: source.map(|source| source.registration),
            job: job.map(|job| job.name),
            result: job.and_then(|job| job.result),
            message,
        };
        Ok(serde_json::to_string(&record)?)
    }
}

impl<T: Terminal> Terminal for ServiceLog<T> {
    fn write(&mut self, text: &str) -> io::Result<()> {
        self.put(
            LogLevel::Info,
            None,
            text.strip_suffix('\n').unwrap_or(text),
        )
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        self.put(LogLevel::Error, None, line)
    }

    fn log(&mut self, level: LogLevel, line: &str) -> io::Result<()> {
        self.put(level, None, line)
    }

    fn log_from(&mut self, level: LogLevel, source: Source<'_>, text: &str) -> io::Result<()> {
        self.put(level, Some(source), text)
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        self.terminal.read_line()
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        self.terminal.read_secret()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use openrunner_protocol::timestamp::parse_utc;
    use serde_json::{Value, json};

    use super::*;
    use crate::listener::Output;
    use crate::serve::Named;
    use crate::serve::tests::Screen;

    const NOW: &str = "2026-12-23T13:45:10.123Z";

    /// A log that writes to a screen, and the settings it follows.
    struct Log {
        screen: Screen,
        level: Rc<Cell<LogLevel>>,
        format: Rc<Cell<LogFormat>>,
        output: Rc<RefCell<ServiceLog<Screen>>>,
    }

    impl Log {
        fn new(level: LogLevel, format: LogFormat) -> Self {
            let screen = Screen::default();
            let level = Rc::new(Cell::new(level));
            let format = Rc::new(Cell::new(format));
            let log = ServiceLog::new(
                screen.clone(),
                Rc::clone(&level),
                Rc::clone(&format),
                || parse_utc(NOW).unwrap(),
            );
            Self {
                screen,
                level,
                format,
                output: Rc::new(RefCell::new(log)),
            }
        }

        fn shown(&self) -> Vec<String> {
            self.screen.0.borrow().clone()
        }
    }

    #[test]
    fn each_level_holds_its_lines_and_those_of_the_levels_before_it() {
        let lines = [
            "error: plain error",
            "error: error",
            "error: warn",
            "plain\n",
            "info\n",
            "debug\n",
            "trace\n",
        ];
        for (level, count) in [
            (LogLevel::Error, 2),
            (LogLevel::Warn, 3),
            (LogLevel::Info, 5),
            (LogLevel::Debug, 6),
            (LogLevel::Trace, 7),
        ] {
            let shown = Log::new(LogLevel::Info, LogFormat::Text);
            shown.level.set(level);
            write_each(&shown);
            assert_eq!(shown.shown(), lines[..count], "{level:?}");
            // The format changes neither the choice nor the stream.
            let json = Log::new(level, LogFormat::Json);
            write_each(&json);
            let errors = lines[..count]
                .iter()
                .filter(|line| line.starts_with("error: "));
            let shown = json.shown();
            assert_eq!(shown.len(), count, "{shown:?}");
            let to_errors = shown.iter().filter(|line| line.starts_with("error: "));
            assert_eq!(to_errors.count(), errors.count(), "{shown:?}");
        }
    }

    /// Writes one line of each kind, the most important first.
    fn write_each(log: &Log) {
        let mut log = log.output.borrow_mut();
        log.write_error("plain error").unwrap();
        log.log(LogLevel::Error, "error").unwrap();
        log.log(LogLevel::Warn, "warn").unwrap();
        log.write("plain\n").unwrap();
        log.log(LogLevel::Info, "info").unwrap();
        log.log(LogLevel::Debug, "debug").unwrap();
        log.log(LogLevel::Trace, "trace").unwrap();
    }

    #[test]
    fn a_json_line_names_its_time_level_and_registration() {
        let log = Log::new(LogLevel::Info, LogFormat::Json);
        Named::new("repo-a", &log.output)
            .line("Running job: build")
            .unwrap();
        log.output.borrow_mut().write("Exiting...\n").unwrap();
        log.output.borrow_mut().write_error("It failed.").unwrap();
        assert_eq!(
            log.shown(),
            [
                "{\"timestamp\":\"2026-12-23T13:45:10.123Z\",\"level\":\"info\",\"registration\":\"repo-a\",\"message\":\"Running job: build\"}\n",
                "{\"timestamp\":\"2026-12-23T13:45:10.123Z\",\"level\":\"info\",\"message\":\"Exiting...\"}\n",
                "error: {\"timestamp\":\"2026-12-23T13:45:10.123Z\",\"level\":\"error\",\"message\":\"It failed.\"}",
            ]
        );
    }

    #[test]
    fn a_json_line_of_a_job_names_the_job_and_its_result() {
        let log = Log::new(LogLevel::Info, LogFormat::Json);
        let mut output = Named::new("repo-a", &log.output);
        for result in [None, Some("Succeeded")] {
            let job = JobEvent {
                name: "build",
                result,
            };
            output.log_job(LogLevel::Info, job, "text").unwrap();
        }
        let read = |line: &String| serde_json::from_str::<Value>(line).unwrap();
        let shown: Vec<Value> = log.shown().iter().map(read).collect();
        let start = json!({
            "timestamp": NOW,
            "level": "info",
            "registration": "repo-a",
            "job": "build",
            "message": "text",
        });
        let mut end = start.clone();
        end["result"] = json!("Succeeded");
        assert_eq!(shown, [start, end]);
    }

    /// The server sends the text, so it must add neither a line nor a field.
    #[test]
    fn a_text_that_looks_like_json_stays_one_value_of_one_line() {
        let forged = "x\",\"level\":\"error\",\"a\":\"\\\"}\n{\"message\":\"\u{1b}[2K\u{9b}2K";
        let log = Log::new(LogLevel::Info, LogFormat::Json);
        let mut output = Named::new("repo-a", &log.output);
        let job = JobEvent {
            name: forged,
            result: None,
        };
        output.log_job(LogLevel::Info, job, forged).unwrap();
        let shown = log.shown();
        assert_eq!(shown.len(), 1);
        let line = shown[0].strip_suffix('\n').unwrap();
        assert!(!line.contains(char::is_control), "{line:?}");
        let record: Value = serde_json::from_str(line).unwrap();
        assert_eq!(record.as_object().unwrap().len(), 5, "{record}");
        assert_eq!(record["level"], "info");
        for field in ["job", "message"] {
            let value = record[field].as_str().unwrap();
            assert!(value.starts_with("x\",\"level\":\"error\""), "{value}");
            assert!(!value.contains(char::is_control), "{value:?}");
        }
    }

    #[test]
    fn an_error_of_more_than_one_line_is_one_json_line() {
        let log = Log::new(LogLevel::Info, LogFormat::Json);
        let error = "config.toml: not valid\n  |\n1 | a =\n";
        log.output.borrow_mut().write_error(error).unwrap();
        let shown = log.shown();
        assert_eq!(shown.len(), 1);
        let line = shown[0].strip_prefix("error: ").unwrap();
        assert_eq!(line.lines().count(), 1, "{line}");
        let record: Value = serde_json::from_str(line).unwrap();
        assert_eq!(record["message"], error);
    }

    #[test]
    fn a_changed_format_holds_for_the_next_line() {
        let log = Log::new(LogLevel::Info, LogFormat::Text);
        let mut output = Named::new("repo-a", &log.output);
        output.line("first").unwrap();
        log.format.set(LogFormat::Json);
        output.line("second").unwrap();
        log.format.set(LogFormat::Text);
        output.line("third").unwrap();
        let shown = log.shown();
        assert_eq!(shown[0], "[repo-a] first\n");
        assert!(shown[1].starts_with('{'), "{shown:?}");
        assert_eq!(shown[2], "[repo-a] third\n");
    }
}
