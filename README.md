# OpenRunner

[Türkçe](README.tr.md) | [Documentation](https://openrunner.keremgok.tr/) | [Releases](https://github.com/Open-Runner/OpenRunner/releases) | [Changelog](CHANGELOG.md)

OpenRunner is an open-source self-hosted runner for GitHub Actions, written in Rust. One process serves many repositories, organizations, and enterprises on `github.com`. With three registrations, it [used about 8 MB of memory at most](#comparison-with-the-official-runner) while it waited for jobs.

[![Film of OpenRunner: idle memory next to the official runner, running jobs, a live log, a failed job, a new registration, the settings, and an AI client over MCP](docs/assets/openrunner-demo.webp)](https://openrunner.keremgok.tr/assets/openrunner-demo.mp4)

Select the picture to watch the film in full quality and with sound.

## Features

- **One service for all registrations**: Add a repository, organization, or enterprise without another installation and without a restart.
- **Host and container jobs**: Plain jobs run directly on the machine and need no Docker. Jobs with `container:`, `services:`, or Docker actions run in Docker. You can also [fix one mode](docs/execution-modes.md) for the server or for a registration.
- **Registration through a GitHub App**: [Connect the server once](docs/github-app.md), then choose its repositories on GitHub.
- **Web interface and MCP server**: [Follow jobs, read logs, and change settings](docs/web-interface.md) from a browser or an AI client. Both are off by default.
- **Signed updates**: `openrunner update` checks the signature of each release, and running jobs end before the service restarts.

## Supported Platforms

| System  | Architecture          | Service         | Docker jobs |
|---------|-----------------------|-----------------|-------------|
| Linux   | `x64`, `arm64`        | `systemd`       | Yes         |
| macOS   | `arm64` Apple Silicon | `LaunchAgent`   | Yes         |
| Windows | `x64`, `arm64`        | Windows service | No          |

## Quick Start

### 1. Install

Download the files for your system from the [Releases](https://github.com/Open-Runner/OpenRunner/releases) page and [verify their signatures](docs/installation.md#verifying-downloads). Homebrew downloads the release itself. Each of these commands also starts the service.

**Debian and Ubuntu**

```sh
sudo apt install ./openrunner_<version>_amd64.deb
```

**RHEL, AlmaLinux, and Fedora**

```sh
sudo dnf install ./openrunner-<version>-1.x86_64.rpm
```

**macOS**

```sh
brew install --cask KilimcininKorOglu/tap/openrunner
```

**Windows**, in PowerShell as an administrator

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -Binary .\openrunner-windows-x64.exe -Version <version> -Apply
```

The [Installation](docs/installation.md) guide covers `arm64`, other Linux distributions, and the install scripts.

### 2. Register

Copy a registration token from **Settings > Actions > Runners > New self-hosted runner** on GitHub. Then run:

```sh
openrunner configure --unattended --url https://github.com/<owner>/<repo> --token <token> --registration <name>
```

- On Linux, put `sudo -u openrunner` in front of the command.
- On Windows, open a new PowerShell window as an administrator first.

The running service takes the registration within a few seconds. Repeat the command with another name for each further repository.

### 3. Use It in a Workflow

```yaml
jobs:
  build:
    runs-on: [self-hosted, openrunner]
```

## Plugin for Coding Agents

The plugin adds a skill that moves the GitHub Actions jobs of a repository onto your OpenRunner server. Install it, open the repository in your agent, and ask the agent to move its jobs to OpenRunner.

| Agent              | Install                                                                                                      | Updates                                                                                 |
|--------------------|--------------------------------------------------------------------------------------------------------------|-----------------------------------------------------------------------------------------|
| Claude Code        | `/plugin install openrunner --marketplace Open-Runner/OpenRunner`                                            | Automatic after you turn on auto-update once: `/plugin`, **Marketplaces**, `openrunner` |
| Codex              | `codex plugin marketplace add Open-Runner/OpenRunner`, then `codex plugin add openrunner@openrunner`         | Automatic                                                                               |
| OpenCode           | `opencode plugin add 'github:Open-Runner/OpenRunner#main::path:plugins/openrunner'`                          | Automatic                                                                               |
| GitHub Copilot CLI | `copilot plugin marketplace add Open-Runner/OpenRunner`, then `copilot plugin install openrunner@openrunner` | `copilot plugin update openrunner`                                                      |
| Devin CLI          | `devin plugins install 'Open-Runner/OpenRunner#plugins/openrunner'`                                          | `devin plugins update openrunner`                                                       |
| Antigravity        | `agy plugin install https://github.com/Open-Runner/OpenRunner/tree/main/plugins/openrunner`                  | Run the install command again                                                           |

## Comparison with the Official Runner

Idle memory with the same three repositories on AlmaLinux `arm64`. The table compares the lowest result of the official runner ([`actions/runner` at `2c08e0f`](https://github.com/actions/runner/commit/2c08e0f25a4a47d58d3b7a04f70bb13cd84861e6)) with the highest result of OpenRunner:

| Runner          | Services | Processes | Threads | Memory (`Pss`) |
|-----------------|----------|-----------|---------|----------------|
| Official runner | 3        | 6         | 65      | 272,278 kB     |
| OpenRunner      | 1        | 1         | 1       | 8,156 kB       |

The 13 workflows of the test repository gave the same conclusions, outputs, masked secrets, and annotations on both runners. The [Benchmarks](docs/benchmarks.md) page has the method and every result.

## Documentation

| Guide                                                                  | Topic                                                        |
|------------------------------------------------------------------------|--------------------------------------------------------------|
| [Quick Start](docs/getting-started.md)                                 | From the download to the first job                           |
| [Installation](docs/installation.md)                                   | Packages, Homebrew, install scripts, and source builds       |
| [Configuration](docs/configuration.md)                                 | `config.toml`, environment variables, limits, and proxies    |
| [CLI Reference](docs/cli.md)                                           | All commands and options                                     |
| [Registrations Through a GitHub App](docs/github-app.md)               | Repositories chosen on GitHub, without a token on the server |
| [Web Interface and MCP](docs/web-interface.md)                         | Management from a browser or an AI client                    |
| [Execution Modes](docs/execution-modes.md)                             | Where a job runs: on the machine or in Docker                |
| [Job Images](docs/job-images.md)                                       | Ready images with build tools for container jobs             |
| [Security and Hooks](docs/security-and-hooks.md)                       | Fork pull requests, permissions, secret masking, and hooks   |
| [Observability and Maintenance](docs/observability-and-maintenance.md) | Prometheus metrics, caches, clean-up, and diagnostic logs    |
| [Updating and Troubleshooting](docs/updating-and-troubleshooting.md)   | Updates, restarts, and solutions to common problems          |
| [Runner Protocol](docs/protocol.md)                                    | The protocol between GitHub and a runner                     |

## Development

`rust-toolchain.toml` pins the Rust version. [Building from Source](docs/installation.md#building-from-source) describes the checks and the release builds. The `Makefile` uses `cargo gc` by default; `CARGO=cargo` selects plain Cargo.

```sh
make build CARGO=cargo   # compile the workspace
make check CARGO=cargo   # run the lints and all tests
```

## License

OpenRunner is licensed under the [Apache License 2.0](LICENSE-APACHE) or the [MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
