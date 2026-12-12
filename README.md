# OpenRunner

[Türkçe](README.tr.md)

OpenRunner is an open-source self-hosted runner for GitHub Actions, written in Rust.

OpenRunner runs container-based GitHub Actions jobs for multiple registrations from a single process.

## Goals

- One process serves many repository, organization and enterprise registrations.
- Low memory use while the runner waits for jobs.
- Every job runs in a new Docker container, and the container is removed when the job ends.
- Linux on x64 and arm64.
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

## License

OpenRunner is licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
