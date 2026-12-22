//! The log of a serving process: its terminal, which leaves out the lines
//! above the level of the settings.

use std::cell::Cell;
use std::io;
use std::rc::Rc;

use crate::command::Terminal;
use crate::config::LogLevel;

/// `terminal` without the lines above `level`. A plain write is information
/// and a plain error line is an error.
pub struct ServiceLog<T> {
    terminal: T,
    level: Rc<Cell<LogLevel>>,
}

impl<T> ServiceLog<T> {
    /// A change of `level` holds for the lines that come after it.
    pub fn new(terminal: T, level: Rc<Cell<LogLevel>>) -> Self {
        Self { terminal, level }
    }
}

impl<T: Terminal> Terminal for ServiceLog<T> {
    fn write(&mut self, text: &str) -> io::Result<()> {
        if self.level.get() < LogLevel::Info {
            return Ok(());
        }
        self.terminal.write(text)
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        self.terminal.write_error(line)
    }

    fn log(&mut self, level: LogLevel, line: &str) -> io::Result<()> {
        if self.level.get() < level {
            return Ok(());
        }
        if level <= LogLevel::Warn {
            self.terminal.write_error(line)
        } else {
            self.terminal.write(&format!("{line}\n"))
        }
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
    use super::*;
    use crate::serve::tests::Screen;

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
            let screen = Screen::default();
            let shared = Rc::new(Cell::new(LogLevel::Info));
            let mut log = ServiceLog::new(screen.clone(), Rc::clone(&shared));
            shared.set(level);
            log.write_error("plain error").unwrap();
            log.log(LogLevel::Error, "error").unwrap();
            log.log(LogLevel::Warn, "warn").unwrap();
            log.write("plain\n").unwrap();
            log.log(LogLevel::Info, "info").unwrap();
            log.log(LogLevel::Debug, "debug").unwrap();
            log.log(LogLevel::Trace, "trace").unwrap();
            assert_eq!(*screen.0.borrow(), lines[..count], "{level:?}");
        }
    }
}
