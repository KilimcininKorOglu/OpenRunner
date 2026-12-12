# OpenRunner

[Türkçe](README.tr.md)

OpenRunner is an open-source self-hosted runner for GitHub Actions, written in Rust.

OpenRunner runs GitHub Actions jobs for multiple registrations from a single process.

## Goals

- One process serves many repository, organization and enterprise registrations.
- Low memory use while the runner waits for jobs.
- On Linux (`x64` and `arm64`), every job runs in a fresh Docker container, and the container is removed when the job ends.
- On Apple Silicon macOS (`arm64`), `execution_mode` defaults to `auto` (hybrid): jobs without `container:` or `services:` execute directly on the host using pinned `darwin-arm64` Node.js runtimes, while jobs defining `container:`, `services:`, or Docker/Dockerfile actions run via Docker when available; `execution_mode` can also pin `host` or `container` globally or per registration.
- github.com.

## Comparison on a test repository

Idle memory and workflow compatibility were measured side by side on AlmaLinux arm64 against the official runner (`actions/runner` at commit `d1eb12d4b115c301201de27d667284e1a80f2ab5`).

### Idle memory

Measured from `/proc/<pid>/smaps_rollup` and `/proc/<pid>/status` while connected and idle (OpenRunner metrics disabled):

| Runner | Registrations | Processes | Threads | `Pss` (kB) | `Pss_Anon` (kB) | `Pss_File` (kB) | `Pss_Shmem` (kB) | `VmRSS` (kB) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Official `actions/runner` | 1 | 1 (`Runner.Listener`) | 19 | 93898 | 20756 | 55414 | 17728 | 99480 |
| OpenRunner | 3 | 1 | 1 | 5264 | 976 | 4288 | 0 | 5276 |

`Pss_Anon` shows the private anonymous heap memory. `Pss_File` varies with the Linux page cache.

### Test repository workflows

All 13 workflows on the test repository produced the same conclusion, outputs, secret masking (`***`), and check-run annotations on both runners. Two additional registrations running from the same OpenRunner process also passed the basic workflow (`14.0s`, `success`).

| Workflow | Conclusion | OpenRunner duration | Official duration | Notes |
| --- | --- | --- | --- | --- |
| `basic` | `success` | `15.0s` | `16.0s` | Environment, output, `PATH`, annotations |
| `action` | `success` | `14.0s` | `15.0s` | Repository checkout archive and directory |
| `secrets` | `success` | `13.0s` | `14.0s` | Inline, env, multi-line and `::add-mask::` masking |
| `steps` | `success` | `77.0s` | `77.0s` | Step ordering, `continue-on-error`, `always()` |
| Dependent jobs (`needs`) | `success` | `19.0s` | `19.0s` | Job `needs` outputs and results |
| `large-log` | `success` | `21.0s` | `19.0s` | Multi-line large log stream integrity |
| `container` | `success` | `10.0s` | `12.0s` | Job container environment and execution |
| `services` | `success` | `14.0s` | `16.0s` | Service container healthcheck and networking |
| `docker-build` | `success` | `10.0s` | `14.0s` | Building and running a Docker image |
| Composite and container actions | `success` | `23.0s` | `75.0s` | Tool cache, cache action, artifacts, composite, Dockerfile, registry action |
| `cancel` | `cancelled` | `17.0s` | `30.0s` | Run cancellation and `if: cancelled()` |
| `timeout` | `failure` | `71.0s` | `83.0s` | Step timeout error, `failure()`, `always()`, skipped `cancelled()` |
| `pull-request` | `success` | `10.0s` | `10.0s` | Pull request metadata and checkout |

Observed environment differences without functional divergence: the official runner opens a separate pull step for registry container actions whereas OpenRunner pulls inside the action step, and the official runner emits a Node runtime deprecation warning when upgrading action runtimes.

## Comparison on a real repository

Side-by-side workflows of a production Go service repository on AlmaLinux arm64 against the official runner (`actions/runner` at commit `d1eb12d4b115c301201de27d667284e1a80f2ab5`):

| Workflow / Job | Conclusion | OpenRunner duration | Official duration | Verified results |
| --- | --- | --- | --- | --- |
| CI / Format, vet, test and build | `success` | `201.0s` (cold cache) | `167.0s` (warm cache) | Checkout, Go toolchain setup with cache save/restore, `gofmt`, `golangci-lint` (0 issues), `go vet`, unit tests and binary build matched; 0 annotations |
| CI / Image build | `success` | `45.0s` (cold layers) | `24.0s` (warm layers) | Checkout and multi-stage Docker image build matched; 0 annotations |
| Cleanup (dry run) / Caches | `success` | `9.0s` | `9.0s` | `actions/github-script` dry-run scan (`scanned=5`, `deleted=0`, `kept=5`, `failed=0`) matched |
| Cleanup (dry run) / Artifacts | `success` | `7.0s` | `8.0s` | `actions/github-script` dry-run scan (`scanned=0`, `deleted=0`, `kept=0`, `failed=0`) matched |

Notes: OpenRunner ran first and populated the Go toolchain, linter, and Docker layer caches that the official runner reused on the second run. In the cleanup workflow, OpenRunner ran inside the container whereas the official runner ran on the host.

## Installation

Static Linux binaries (`openrunner-linux-x64` and `openrunner-linux-arm64`), the Apple Silicon macOS binary (`openrunner-darwin-arm64`), `SHA256SUMS`, and `.minisig` signatures are published on the GitHub Releases page.

Verify a downloaded binary with `sha256sum` (`shasum -a 256` on macOS) and `minisign` using the embedded public key:

```sh
minisign -Vm SHA256SUMS -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
sha256sum -c SHA256SUMS --ignore-missing
minisign -Vm openrunner-linux-x64 -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
```

### Linux (`systemd`)

Install the `openrunner` system user, `/etc/openrunner`, `/var/lib/openrunner/versions/<version>/openrunner`, `/usr/local/bin/openrunner`, and the `systemd` unit (`deploy/openrunner.service`) with `deploy/install.sh` (dry-run by default; pass `--apply` to write):

```sh
sudo deploy/install.sh --binary ./openrunner-linux-x64 --version <version> --apply
```

On SELinux-enforcing hosts, `deploy/install.sh` labels `<data_dir>/versions` as `bin_t` (persistently via `semanage fcontext` and `restorecon` when `policycoreutils-python-utils` is installed, or via `chcon` otherwise) so `systemd` can execute versioned binaries.

Add one or more repository, organization, or enterprise registrations, then enable and start the service:

```sh
sudo -u openrunner openrunner configure --unattended --url <url> --token <token> --registration <name>
sudo systemctl enable --now openrunner
```

### macOS (Apple Silicon, `LaunchAgent`)

Install the versioned binary, `$HOME/.config/openrunner/config.toml`, `$HOME/.local/share/openrunner`, `$HOME/.local/bin/openrunner`, and the user `LaunchAgent` plist with `deploy/install-macos.sh` (dry-run by default; pass `--apply` to write and load via `launchctl`):

```sh
deploy/install-macos.sh --binary ./openrunner-darwin-arm64 --version <version> --apply
```

Add one or more registrations using the installed config and restart the `LaunchAgent`:

```sh
OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml" "$HOME/.local/bin/openrunner" configure --unattended --url <url> --token <token> --registration <name>
launchctl kickstart -k "gui/$(id -u)/com.openrunner.agent"
```

## Configuration

Settings live in `/etc/openrunner/config.toml` on Linux installs (`$HOME/.config/openrunner/config.toml` on macOS LaunchAgent installs; override path with `OPENRUNNER_CONFIG`). Every TOML key can also be set via an `OPENRUNNER_<KEY>` environment variable, which takes precedence:

| Key | Environment variable | Purpose |
| --- | --- | --- |
| `data_dir` | `OPENRUNNER_DATA_DIR` | Data directory for registrations, caches, work and versions |
| `default_image` | `OPENRUNNER_DEFAULT_IMAGE` | Job container image when no `container:` is specified (Linux jobs and macOS `container`/service-only jobs) |
| `execution_mode` | `OPENRUNNER_EXECUTION_MODE` | Job execution policy on macOS (`auto`, `host`, or `container`; default `auto`) |
| `label` | `OPENRUNNER_LABEL` | System label added to each registration |
| `log_level` | `OPENRUNNER_LOG_LEVEL` | Minimum log level (`error`, `warn`, `info`, `debug`, `trace`) |
| `cache_max_size` | `OPENRUNNER_CACHE_MAX_SIZE` | Shared action and tool cache limit (for example `10GB`) |
| `fork_pull_requests_disabled` | `OPENRUNNER_FORK_PULL_REQUESTS_DISABLED` | Registration names that reject fork pull request jobs |
| `metrics_listen` | `OPENRUNNER_METRICS_LISTEN` | Optional `ip:port` socket address for Prometheus `/metrics` |
| `update_url` | `OPENRUNNER_UPDATE_URL` | Base HTTPS URL for release metadata queries |
| `bin_link` | `OPENRUNNER_BIN_LINK` | Symlink path updated by `openrunner update` |

Per-registration container CPU/memory limits and execution mode overrides can be configured under `[registrations.<name>]` (`cpus`, `memory`, `execution_mode`) or via `OPENRUNNER_REGISTRATION_LIMITS` and `OPENRUNNER_REGISTRATION_EXECUTION_MODES`. Commands: `openrunner configure`, `openrunner remove`, `openrunner run`, `openrunner update`.

## Updating

`openrunner update` queries GitHub Releases over HTTPS, verifies `SHA256SUMS.minisig`, `SHA256SUMS`, the binary `.minisig` signature against the embedded public key, and the executable header (ELF on Linux, 64-bit Mach-O on Apple Silicon macOS), writes `<data_dir>/versions/<version>/openrunner`, and atomically swaps `bin_link`:

```sh
openrunner update --check
openrunner update
openrunner update --version <version>
```

After updating the binary, restart the service (`sudo systemctl restart openrunner` on Linux, or `launchctl kickstart -k "gui/$(id -u)/com.openrunner.agent"` on macOS) to switch the running daemon to the new version.

## Repository layout

- `crates/openrunner-protocol/`: the client for the runner protocol.
- `crates/openrunner/`: the `openrunner` binary.
- `docs/protocol.md`: the protocol between a self-hosted runner and github.com, with the source and the recorded traffic behind each statement.
- `tests/fixtures/protocol/`: recorded protocol exchanges between GitHub and two runner clients, one JSON file per request and response. Secrets, account names and ids are replaced with fake values.
- `tools/capture/`: the tools that scrub recorded traffic into these fixtures and check that no recorded value reaches a public file. See [tools/capture/README.md](tools/capture/README.md).

## Building

The Rust toolchain is pinned in `rust-toolchain.toml`.

- `make check`: formatting, clippy, tests, the cyclomatic complexity limit and the checks of the capture tools. The `lizard`, `uv` and `pyright` commands must be installed.
- `make musl`: static release binaries for x64 and arm64 Linux. It needs `cargo-zigbuild` and the zig release that `zig_pin` in `tools/icu/build.sh` names, from the Python `ziglang` package: `uv tool install ziglang==<zig_pin>`. Another zig stops the build, because the malloc that newer zig gives musl targets keeps freed memory and the runner's memory grows with every job. `ZIG_PYTHON` names another python that has the package.
- Apple Silicon macOS release binary: run `tools/icu/build.sh aarch64-apple-darwin` then `cargo build --release --target aarch64-apple-darwin` on macOS.

## License

OpenRunner is licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
