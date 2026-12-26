# OpenRunner

[Türkçe](README.tr.md)

OpenRunner is an open-source self-hosted runner for GitHub Actions (`github.com`), written in Rust.

One `openrunner` process serves many repository, organization, and enterprise registrations concurrently while using minimal memory while idle.

[![Film of OpenRunner: idle memory next to the official runner, running jobs, a live log, a failed job, a new registration, the settings, and an AI client over MCP](docs/assets/openrunner-demo.webp)](https://openrunner.keremgok.tr/assets/openrunner-demo.mp4)

Select the picture to open the film in full quality and with sound. The [Web Interface and MCP](docs/web-interface.md) guide explains how to turn the web interface on.

## Goals

- One process serves many repository, organization, and enterprise registrations.
- Low memory use while the runner waits for jobs.
- Linux (`x64` and `arm64`), Apple Silicon macOS (`arm64`), and Windows (`x64` and `arm64`). Windows runs plain jobs on the machine and refuses `container:`, `services:`, and Docker actions.
- On Linux and macOS, `execution_mode` defaults to `auto` (hybrid): plain jobs execute directly on the host without requiring Docker, while jobs defining `container:`, `services:`, or Docker/Dockerfile actions run via Docker when available; `execution_mode` can also pin `host` or `container` globally or per registration, and created containers are removed when the job ends.
- `github.com`.

## Documentation

Browse the full documentation site at **https://openrunner.keremgok.tr/** or read any topic directly below:

| Guide                                                                  | Covers                                                                                                                                                                                         |
|------------------------------------------------------------------------|------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| [Overview](docs/index.md)                                              | Capabilities, supported platforms, and documentation map                                                                                                                                       |
| [Quick Start](docs/getting-started.md)                                 | Download, signature verification, service setup, registration, and smoke workflow                                                                                                              |
| [Installation](docs/installation.md)                                   | Release artifacts, `.deb` and `.rpm` packages, Homebrew, `deploy/install.sh`, SELinux `bin_t`, `deploy/install-macos.sh`, `deploy/install.ps1` for Windows, and source builds                  |
| [CLI Reference](docs/cli.md)                                           | `configure`, `remove`, `run`, `update`, `reload`, `list`, `status`, `doctor`, `settings`, `set`, `web-password`, `mcp-token`, `app connect`, compatibility flags, and `ACTIONS_RUNNER_INPUT_*` |
| [Configuration](docs/configuration.md)                                 | `config.toml`, `OPENRUNNER_*` overrides, per-registration limits and environment variables, proxies, and HTTP tuning                                                                           |
| [Registrations Through a GitHub App](docs/github-app.md)               | Connecting a server once and choosing its repositories on GitHub, without a token on the server                                                                                                |
| [Web Interface and MCP](docs/web-interface.md)                         | Managing the service from a browser or an AI client, SSH tunnel, reverse proxy, and MCP tools                                                                                                  |
| [Execution Modes](docs/execution-modes.md)                             | `auto`, `host`, and `container` behavior, Docker-less hosts, and Node.js `externals`                                                                                                           |
| [Job Images](docs/job-images.md)                                       | Images with the common build tools and one language each, their tags, and fixed versions                                                                                                       |
| [Security and Hooks](docs/security-and-hooks.md)                       | Fork PR blocking, `0600` permissions, masking, TLS, `systemd` hardening, and job hooks                                                                                                         |
| [Observability and Maintenance](docs/observability-and-maintenance.md) | Prometheus `/metrics`, startup crash cleanup, shared caches, removal of old Docker images, and diagnostic logs                                                                                 |
| [Updating and Troubleshooting](docs/updating-and-troubleshooting.md)   | Signed `openrunner update`, service restarts, and common issue fixes                                                                                                                           |
| [Benchmarks](docs/benchmarks.md)                                       | Side-by-side idle memory, testbed workflows, and production Go repo comparison                                                                                                                 |
| [Runner Protocol](docs/protocol.md)                                    | HTTP/WebSocket protocol specification backed by source references and scrubbed captures                                                                                                        |

## Benchmarks Summary

Idle memory was measured on AlmaLinux arm64 with the same three repositories for both runners. The table compares the lowest result of the official runner (`actions/runner` at commit `2c08e0f25a4a47d58d3b7a04f70bb13cd84861e6`) with the highest result of OpenRunner, which used 33 times less memory:

| Runner                    | Registrations | Services | Processes | Threads | `Pss` (kB) | `Pss_Anon` (kB) | `Pss_File` (kB) | `Pss_Shmem` (kB) | `VmRSS` (kB) |
|---------------------------|---------------|----------|-----------|---------|------------|-----------------|-----------------|------------------|--------------|
| Official `actions/runner` | 3             | 3        | 6         | 65      | 272278     | 104336          | 115754          | 52190            | 299072       |
| OpenRunner                | 3             | 1        | 1         | 1       | 8156       | 1064            | 7092            | 0                | 8168         |

Workflow compatibility was compared with `actions/runner` at commit `d1eb12d4b115c301201de27d667284e1a80f2ab5`. All 13 test repository workflows (including `container`, `services`, `docker-build`, composite/container actions, `cancel`, `timeout`, and `pull-request`) and production Go service repository CI and cleanup workflows produced matching conclusions, outputs, secret masking (`***`), and check-run annotations. See [Benchmarks](docs/benchmarks.md) for the full tables.

## Quick Start

Static Linux binaries (`openrunner-linux-x64` and `openrunner-linux-arm64`), the Apple Silicon macOS binary (`openrunner-darwin-arm64`), the Windows binaries (`openrunner-windows-x64.exe` and `openrunner-windows-arm64.exe`) with `install.ps1`, `.deb` and `.rpm` packages for Linux, `SHA256SUMS`, and `.minisig` signatures are published on GitHub Releases.

Verify downloads with `minisign` using the embedded public key, then install and register:

```sh
minisign -Vm SHA256SUMS -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
sha256sum -c SHA256SUMS --ignore-missing
minisign -Vm openrunner-linux-x64 -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
```

### Linux (`systemd`)

A `.deb` or `.rpm` package installs OpenRunner and starts the service:

```sh
sudo apt install ./openrunner_<version>_amd64.deb      # Debian, Ubuntu
sudo dnf install ./openrunner-<version>-1.x86_64.rpm   # RHEL, AlmaLinux, Fedora
sudo -u openrunner openrunner configure --unattended --url <url> --token <token> --registration <name>
```

With the install script:

```sh
sudo deploy/install.sh --binary ./openrunner-linux-x64 --version <version> --apply
sudo -u openrunner openrunner configure --unattended --url <url> --token <token> --registration <name>
sudo systemctl enable --now openrunner
```

### macOS (Apple Silicon, `LaunchAgent`)

With Homebrew, one command installs OpenRunner and starts the service:

```sh
brew install --cask KilimcininKorOglu/tap/openrunner
openrunner configure --unattended --url <url> --token <token> --registration <name>
```

With the install script:

```sh
deploy/install-macos.sh --binary ./openrunner-darwin-arm64 --version <version> --apply
OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml" "$HOME/.local/bin/openrunner" configure --unattended --url <url> --token <token> --registration <name>
```

### Windows (service)

In PowerShell as an administrator. The second command needs a new window, so that it knows the `openrunner` command:

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -Binary .\openrunner-windows-x64.exe -Version <version> -Apply
openrunner configure --unattended --url <url> --token <token> --registration <name>
```

See the [Quick Start](docs/getting-started.md), [Installation](docs/installation.md), [Configuration](docs/configuration.md), and [Updating and Troubleshooting](docs/updating-and-troubleshooting.md) guides for all options and details.

## Plugin for Coding Agents

The plugin brings a skill that moves the GitHub Actions jobs of a repository onto your OpenRunner server. Install it once in your agent, open the repository there, and ask the agent to move its jobs to OpenRunner.

| Agent              | Install                                                                                                      | Updates                                                                                  |
|--------------------|--------------------------------------------------------------------------------------------------------------|------------------------------------------------------------------------------------------|
| Claude Code        | In a session: `/plugin install openrunner --marketplace Open-Runner/OpenRunner`                              | Automatic after you turn on auto-update once: `/plugin`, **Marketplaces**, `openrunner`  |
| Codex              | `codex plugin marketplace add Open-Runner/OpenRunner`, then `codex plugin add openrunner@openrunner`         | Automatic at the start of Codex                                                          |
| OpenCode           | `opencode plugin add 'github:Open-Runner/OpenRunner#main::path:plugins/openrunner'`                          | Automatic at the start and every 24 hours                                                |
| Devin CLI          | `devin plugins install 'Open-Runner/OpenRunner#plugins/openrunner'`                                          | `devin plugins update openrunner`                                                        |
| GitHub Copilot CLI | `copilot plugin marketplace add Open-Runner/OpenRunner`, then `copilot plugin install openrunner@openrunner` | `copilot plugin update openrunner`, or automatic with `autoUpdate: true` in the settings |
| Antigravity        | `agy plugin install https://github.com/Open-Runner/OpenRunner/tree/main/plugins/openrunner`                  | Run the install command again                                                            |

If you copied the skill to `~/.claude/skills/openrunner/` before, delete that copy, because it gets no updates.

## Repository Layout

- `crates/openrunner-protocol/`: the client for the runner protocol.
- `crates/openrunner/`: the `openrunner` binary.
- `plugins/openrunner/`: the [plugin for coding agents](#plugin-for-coding-agents), with the skill that moves a repository onto an OpenRunner server.
- `docs/`: bilingual end-user guides (`*.md` / `*.tr.md`) and `protocol.md` (with `mkdocs.yml` for GitHub Pages).
- `tests/fixtures/protocol/`: recorded protocol exchanges between GitHub and two runner clients, with fake values in place of secrets, account names, and IDs.
- `tools/capture/`: tools that scrub recorded traffic and check that no recorded value reaches a public file. See [tools/capture/README.md](tools/capture/README.md).

## Building

The Rust toolchain is pinned in `rust-toolchain.toml`.

- `make check`: formatting, clippy, tests (the web interface scripts need Node.js), cyclomatic complexity limit (`lizard -C 10`), and capture tool checks (`uv`, `pyright`).
- `make musl`: static release binaries for x64 and arm64 Linux using `cargo-zigbuild` and the pinned Zig version (`zig_pin` in `tools/icu/build.sh`, `ZIG_PYTHON`).
- Apple Silicon macOS release binary: run `tools/icu/build.sh aarch64-apple-darwin` then `cargo build --release --target aarch64-apple-darwin` on macOS.

## License

OpenRunner is licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
