//! `OpenRunner`: a self-hosted runner for GitHub Actions.

use clap::Parser;

/// Self-hosted runner for GitHub Actions that serves many registrations from one process.
#[derive(Parser)]
#[command(name = "openrunner", version)]
struct Cli {}

fn main() {
    Cli::parse();
}

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }
}
