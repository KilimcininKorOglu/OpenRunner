//! `openrunner list`: the registrations on disk. It reads only their
//! settings files, never a credential or a key, and needs no running service.

use std::io;

use crate::command::Terminal;
use crate::config::Config;
use crate::registration::RegistrationDir;
use crate::registrations::{Registrations, StoreError};
use crate::serve::one_line;

/// Shown in place of the registrations when there is none.
pub const NONE: &str = "No registration. 'openrunner configure' adds one.\n";

/// Shown for a registration whose settings hold no GitHub address.
const NO_ADDRESS: &str = "-";

/// The space between two columns.
const GAP: &str = "  ";

#[derive(Debug, thiserror::Error)]
pub enum ListError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Terminal(#[from] io::Error),
}

/// Writes a line for each registration of `config`: its name, its GitHub
/// address and where its jobs run. One that cannot be read gets the reason
/// in place of the two. Returns whether all of them could be read.
///
/// # Errors
///
/// Fails when the registrations cannot be listed or `terminal` cannot be
/// written.
pub fn list<T: Terminal>(config: &Config, terminal: &mut T) -> Result<bool, ListError> {
    let store = Registrations::new(&config.data_dir);
    let mut readable = true;
    let mut rows = Vec::new();
    for name in store.names()? {
        let row = match RegistrationDir::new(store.dir(&name)).load_settings() {
            Ok(settings) => {
                let address = settings.github_url.filter(|url| !url.is_empty());
                let mode = config.execution_policy(&name).name();
                let address = address.unwrap_or_else(|| NO_ADDRESS.to_owned());
                vec![name, address, mode.to_owned()]
            }
            Err(error) => {
                readable = false;
                vec![name, format!("error: {error}")]
            }
        };
        rows.push(row);
    }
    let text = if rows.is_empty() {
        NONE.to_owned()
    } else {
        columns(&rows)
    };
    terminal.write(&text)?;
    Ok(readable)
}

/// A line for each of `rows`, its cells below those of the other rows. The
/// last cell of a row takes no part in the width of its column. Control
/// characters are escaped, so a cell stays on its line.
#[must_use]
pub fn columns(rows: &[Vec<String>]) -> String {
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| row.iter().map(|cell| one_line(cell)).collect())
        .collect();
    let widths = widths(&rows);
    let mut text = String::new();
    for row in &rows {
        for (index, cell) in row.iter().enumerate() {
            text.push_str(cell);
            if index + 1 < row.len() {
                let missing = widths[index] - cell.chars().count();
                text.extend(std::iter::repeat_n(' ', missing));
                text.push_str(GAP);
            }
        }
        text.push('\n');
    }
    text
}

/// The width of each column: its longest cell that another cell follows.
fn widths(rows: &[Vec<String>]) -> Vec<usize> {
    let mut widths: Vec<usize> = Vec::new();
    for row in rows {
        let followed = row.len().saturating_sub(1);
        widths.resize(widths.len().max(followed), 0);
        for (width, cell) in widths.iter_mut().zip(&row[..followed]) {
            *width = (*width).max(cell.chars().count());
        }
    }
    widths
}

#[cfg(test)]
#[path = "list_tests.rs"]
mod tests;
