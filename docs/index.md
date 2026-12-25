# OpenRunner

OpenRunner is an open-source self-hosted runner for GitHub Actions (`github.com`), written in Rust.

One `openrunner` process serves multiple repository, organization, and enterprise registrations concurrently while using minimal memory while idle.

## Key Capabilities

- **Single-process multi-registration**: Configure multiple repositories, organizations, or enterprises under one `data_dir` and run them from one service.
- **Low idle footprint**: Connects with a single-threaded Tokio runtime, minimal dependencies, and static musl binaries on Linux. In idle memory measurements with 3 registrations on AlmaLinux arm64, OpenRunner used at most 8156 kB `Pss`, and the official runner used at least 272278 kB. The [Benchmarks](benchmarks.md) page has every value.
- **Hybrid execution (`auto`, `host`, `container`)**: By default (`execution_mode = "auto"`), plain jobs execute directly on the host without requiring Docker, while jobs using `container:`, `services:`, Docker registry actions, or Dockerfile actions run in Docker containers when Docker is available.
- **Cross-platform support**: Published static Linux binaries (`linux-x64` and `linux-arm64`), an Apple Silicon macOS binary (`darwin-arm64`), and Windows binaries (`windows-x64` and `windows-arm64`), each signed with `minisign` and verified during `openrunner update`.
- **Drop-in `systemd`, `LaunchAgent`, and Windows service deployment**: Install scripts (`deploy/install.sh`, `deploy/install-macos.sh`, and `deploy/install.ps1`) preview changes in dry-run mode first, let only the service account and the administrators read the settings, apply SELinux `bin_t` labels where enforcing, and switch versions atomically.
- **Built-in observability and controls**: Optional Prometheus `/metrics` endpoint, fork pull request rejection per registration, shared action/tool cache size limits, startup crash cleanup, and pre/post-job hook scripts.
- **Optional web interface and MCP server**: Follow jobs live, read their logs, change settings, add registrations, and install updates from a browser or from an AI client. Both are off by default and listen only on the machine itself.

## Supported Platforms

| Target              | Release Artifact               | Service Manager                           | Hybrid `auto` Behavior                                                 |
|---------------------|--------------------------------|-------------------------------------------|------------------------------------------------------------------------|
| Linux `x86_64`      | `openrunner-linux-x64`         | `systemd` (`deploy/install.sh`)           | Host steps native; `container:`/`services:`/Docker actions via Docker  |
| Linux `aarch64`     | `openrunner-linux-arm64`       | `systemd` (`deploy/install.sh`)           | Host steps native; `container:`/`services:`/Docker actions via Docker  |
| macOS Apple Silicon | `openrunner-darwin-arm64`      | `LaunchAgent` (`deploy/install-macos.sh`) | Host steps native; `container:`/`services:`/Docker actions via Docker  |
| Windows `x64`       | `openrunner-windows-x64.exe`   | Windows service (`deploy/install.ps1`)    | Host steps native; `container:`/`services:`/Docker actions are refused |
| Windows `arm64`     | `openrunner-windows-arm64.exe` | Windows service (`deploy/install.ps1`)    | Host steps native; `container:`/`services:`/Docker actions are refused |

## Documentation Map

| Guide                                                             | Topic                                                                                                                 |
|-------------------------------------------------------------------|-----------------------------------------------------------------------------------------------------------------------|
| [Quick Start](getting-started.md)                                 | Download, verify, install, register, and run your first job                                                           |
| [Installation](installation.md)                                   | Release verification, Linux `systemd`, macOS `LaunchAgent`, Windows, and source builds                                |
| [CLI Reference](cli.md)                                           | Commands, flags, compatibility options, and `ACTIONS_RUNNER_INPUT_*` variables                                        |
| [Configuration](configuration.md)                                 | `config.toml`, `OPENRUNNER_*` environment overrides, limits, proxies, and HTTP tuning                                 |
| [Registrations Through a GitHub App](github-app.md)               | Connecting a server once and choosing its repositories on GitHub, without a token on the server                       |
| [Web Interface and MCP](web-interface.md)                         | Turning both on, SSH tunnel and reverse proxy, the pages, MCP tools, and what to know before you connect an AI client |
| [Execution Modes](execution-modes.md)                             | How `auto`, `host`, and `container` modes select host runtimes and Docker containers                                  |
| [Job Images](job-images.md)                                       | Images with the common build tools and one language each, their tags, and fixed versions                              |
| [Security and Hooks](security-and-hooks.md)                       | Fork PR blocking, file permissions, secret masking, TLS, hardening, and job hooks                                     |
| [Observability and Maintenance](observability-and-maintenance.md) | Prometheus `/metrics`, startup crash cleanup, shared caches, and diagnostic logs                                      |
| [Updating and Troubleshooting](updating-and-troubleshooting.md)   | Signed `openrunner update`, service restarts, and common issue diagnostics                                            |
| [Benchmarks](benchmarks.md)                                       | Side-by-side memory and workflow benchmarks against `actions/runner`                                                  |
| [Runner Protocol](protocol.md)                                    | Wire protocol specification backed by source references and scrubbed captures                                         |
