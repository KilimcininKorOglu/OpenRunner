//! The looks for a new version while a process serves, and the installation
//! of the one that is found while the setting `auto_update` is on. The admin
//! needs to ask for nothing then.

use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::time::Duration;

use tokio::sync::watch;

use crate::command::Terminal;
use crate::config::LogLevel;
use crate::manage::Manager;
use crate::operation::OperationError;
use crate::serve::{one_line, turned};
use crate::updates::{Looks, Updates};

/// What looks for new versions and installs them.
pub struct AutoUpdate {
    pub manager: Rc<Manager>,
    pub updates: Rc<Updates>,
    /// The setting `auto_update`.
    pub is_on: watch::Receiver<bool>,
    /// Whether the admin is shown a new version. The process looks for one
    /// then also while the setting is off.
    pub is_shown: bool,
}

impl AutoUpdate {
    /// Looks for a new version now and then as `looks` tells, and at once
    /// when the setting is turned on. A look or an installation that fails is
    /// written and comes again with the next look.
    ///
    /// # Errors
    ///
    /// Fails when a line cannot be written to `terminal`.
    pub async fn follow<T: Terminal>(
        mut self,
        looks: Looks,
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<()> {
        tokio::time::sleep(looks.first).await;
        loop {
            if !self.is_shown {
                turned(&mut self.is_on).await;
            }
            let found = self.look(terminal).await?;
            let is_on = *self.is_on.borrow_and_update();
            let wait = match found {
                Some(version) if is_on => self.install(&version, looks, terminal)?,
                _ => looks.interval,
            };
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = turned_on(&mut self.is_on) => {}
            }
        }
    }

    /// The new version, if this look finds one.
    async fn look<T: Terminal>(&self, terminal: &Rc<RefCell<T>>) -> io::Result<Option<String>> {
        if let Err(error) = self.updates.look().await {
            let error = one_line(&error.to_string());
            let line = format!("The look for a new version failed: {error}");
            terminal.borrow_mut().log(LogLevel::Warn, &line)?;
            return Ok(None);
        }
        Ok(self.updates.new_version())
    }

    /// Starts to install `version` in the way the admin does, and returns the
    /// wait before the next look.
    fn install<T: Terminal>(
        &self,
        version: &str,
        looks: Looks,
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<Duration> {
        if self.manager.is_restarting() {
            return Ok(looks.interval);
        }
        let refused = if self.updates.is_installed(version) {
            // This process would restart on it again and again.
            "it was installed before, but the program there has another version".to_owned()
        } else {
            match self.manager.update() {
                Ok(_) => {
                    let line = format!("Installing version {version}, because auto_update is on.");
                    terminal.borrow_mut().log(LogLevel::Info, &line)?;
                    return Ok(looks.interval);
                }
                // The other operation does not take long.
                Err(OperationError::Busy) => return Ok(looks.first),
                Err(error) => one_line(&error.to_string()),
            }
        };
        let line = format!("The new version {version} is not installed: {refused}");
        terminal.borrow_mut().log(LogLevel::Warn, &line)?;
        Ok(looks.interval)
    }
}

/// Waits until `signal` changes to true. Without a sender it never does.
pub(crate) async fn turned_on(signal: &mut watch::Receiver<bool>) {
    while signal.changed().await.is_ok() {
        if *signal.borrow_and_update() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

#[cfg(test)]
#[path = "auto_update_tests.rs"]
mod tests;
