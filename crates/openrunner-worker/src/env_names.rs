//! How the names of environment variables compare, and the variable that
//! holds the search path.

use openrunner_expr::eq_ignore_case;

/// The rule for the names of environment variables.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvNames {
    /// Two names in another case are two variables.
    Exact,
    /// Two names in another case are one variable, as on Windows.
    IgnoreCase,
}

impl EnvNames {
    /// The rule of this system.
    pub const HOST: Self = if cfg!(windows) {
        Self::IgnoreCase
    } else {
        Self::Exact
    };

    /// The variable that holds the search path.
    #[must_use]
    pub const fn path(self) -> &'static str {
        match self {
            Self::Exact => "PATH",
            Self::IgnoreCase => "Path",
        }
    }

    /// What separates the parts of the search path.
    #[must_use]
    pub const fn path_separator(self) -> char {
        match self {
            Self::Exact => ':',
            Self::IgnoreCase => ';',
        }
    }

    /// Whether two names are the name of one variable.
    #[must_use]
    pub fn same(self, left: &str, right: &str) -> bool {
        match self {
            Self::Exact => left == right,
            Self::IgnoreCase => eq_ignore_case(left, right),
        }
    }

    /// The value of `name` in `env`; the last one counts.
    #[must_use]
    pub fn get(self, env: &[(String, String)], name: &str) -> Option<String> {
        env.iter()
            .rfind(|(key, _)| self.same(key, name))
            .map(|(_, value)| value.clone())
    }

    /// Sets `name` to `value` in `env`: a held name keeps its place and
    /// spelling.
    pub fn set(self, env: &mut Vec<(String, String)>, name: String, value: String) {
        match env.iter_mut().find(|(key, _)| self.same(key, &name)) {
            Some((_, held)) => *held = value,
            None => env.push((name, value)),
        }
    }
}

#[cfg(test)]
#[path = "env_names_tests.rs"]
mod tests;
