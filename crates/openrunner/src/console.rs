//! The real [`Terminal`]: standard input, output and error, and the
//! terminal device for secrets (`Terminal.cs`).

use std::io::{self, BufRead, IsTerminal, Read, Write};

use crate::command::Terminal;

/// The longest input line taken, in bytes; a longer line is refused instead
/// of filling memory.
pub const MAX_LINE_BYTES: u64 = 64 * 1024;

/// Reads a secret without echo; `None` at the end of input.
pub type SecretReader = fn() -> io::Result<Option<String>>;

pub struct Console<R, W, E> {
    input: R,
    output: W,
    errors: E,
    /// Reads secrets from the terminal; secrets come from `input` without it.
    secret: Option<SecretReader>,
}

impl<R, W, E> Console<R, W, E> {
    pub fn new(input: R, output: W, errors: E, secret: Option<SecretReader>) -> Self {
        Self {
            input,
            output,
            errors,
            secret,
        }
    }
}

/// The process console. Secrets are read from the terminal with a `*` for
/// each character, like `Terminal.ReadSecret`, when standard input is a
/// terminal; otherwise they are read as lines, so a script can pipe them.
#[must_use]
pub fn standard() -> Console<io::StdinLock<'static>, io::Stdout, io::Stderr> {
    let stdin = io::stdin();
    let secret = stdin
        .is_terminal()
        .then_some(read_tty_secret as SecretReader);
    Console::new(stdin.lock(), io::stdout(), io::stderr(), secret)
}

/// A secret from the terminal device. Ctrl-D on an empty answer is the end
/// of input.
fn read_tty_secret() -> io::Result<Option<String>> {
    let config = rpassword::ConfigBuilder::new()
        .password_feedback_mask('*')
        .build();
    match rpassword::read_password_with_config(config) {
        Ok(secret) => Ok(Some(secret)),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(error) => Err(error),
    }
}

impl<R: BufRead, W: Write, E: Write> Terminal for Console<R, W, E> {
    fn write(&mut self, text: &str) -> io::Result<()> {
        self.output.write_all(text.as_bytes())?;
        self.output.flush()
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        writeln!(self.errors, "{line}")?;
        self.errors.flush()
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        read_line(&mut self.input)
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        match self.secret {
            Some(read) => read(),
            None => self.read_line(),
        }
    }
}

/// One line without `\n` or `\r\n`; `None` at the end of input. A last line
/// without a line end counts.
///
/// # Errors
///
/// Fails when the input fails, or the line is longer than
/// [`MAX_LINE_BYTES`] or is not UTF-8 text.
pub fn read_line(input: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    let read = input
        .by_ref()
        .take(MAX_LINE_BYTES + 1)
        .read_until(b'\n', &mut bytes)?;
    if read == 0 {
        return Ok(None);
    }
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    } else if bytes.len() as u64 > MAX_LINE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("an input line is longer than {MAX_LINE_BYTES} bytes"),
        ));
    }
    String::from_utf8(bytes).map(Some).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "an input line is not UTF-8 text",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn console(input: &[u8]) -> Console<&[u8], Vec<u8>, Vec<u8>> {
        Console::new(input, Vec::new(), Vec::new(), None)
    }

    #[test]
    fn lines_come_without_their_line_end_until_the_end_of_input() {
        let mut console = console(b"first\r\nsecond\n\nlast");
        assert_eq!(console.read_line().unwrap().as_deref(), Some("first"));
        assert_eq!(console.read_line().unwrap().as_deref(), Some("second"));
        assert_eq!(console.read_line().unwrap().as_deref(), Some(""));
        assert_eq!(console.read_line().unwrap().as_deref(), Some("last"));
        assert_eq!(console.read_line().unwrap(), None);
    }

    #[test]
    fn a_line_longer_than_the_limit_is_refused() {
        let longest = vec![b'x'; 64 * 1024];
        let mut input = longest.clone();
        input.push(b'\n');
        let mut console = console(&input);
        assert_eq!(
            console.read_line().unwrap().map(|line| line.len()),
            Some(65_536)
        );
        let mut input = vec![b'x'; 64 * 1024 + 1];
        input.push(b'\n');
        let error = console_line_error(&input);
        assert_eq!(error, "an input line is longer than 65536 bytes");
    }

    fn console_line_error(input: &[u8]) -> String {
        console(input).read_line().unwrap_err().to_string()
    }

    #[test]
    fn a_line_that_is_not_text_is_refused() {
        assert_eq!(
            console_line_error(b"\xff\xfe\n"),
            "an input line is not UTF-8 text"
        );
    }

    #[test]
    fn without_a_terminal_a_secret_is_read_as_a_line() {
        let mut console = console(b"value-for-tests\n");
        assert_eq!(
            console.read_secret().unwrap().as_deref(),
            Some("value-for-tests")
        );
        assert_eq!(console.read_secret().unwrap(), None);
    }

    #[test]
    fn with_a_terminal_a_secret_comes_from_it() {
        #[expect(
            clippy::unnecessary_wraps,
            reason = "a SecretReader returns io::Result"
        )]
        fn from_terminal() -> io::Result<Option<String>> {
            Ok(Some("typed".to_owned()))
        }
        let mut console =
            Console::new(&b"piped\n"[..], Vec::new(), Vec::new(), Some(from_terminal));
        assert_eq!(console.read_secret().unwrap().as_deref(), Some("typed"));
        assert_eq!(console.read_line().unwrap().as_deref(), Some("piped"));
    }

    #[test]
    fn output_is_written_as_it_is_and_errors_as_lines() {
        let mut console = console(b"");
        console.write("prompt ").unwrap();
        console.write_error("failed").unwrap();
        assert_eq!(console.output, b"prompt ");
        assert_eq!(console.errors, b"failed\n");
    }
}
