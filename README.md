# OpenRunner

[Türkçe](README.tr.md)

OpenRunner is an open-source self-hosted runner for GitHub Actions, written in Rust.

OpenRunner is in early development. It cannot run jobs yet.

## Goals

- One process serves many repository, organization and enterprise registrations.
- Low memory use while the runner waits for jobs.
- Every job runs in a new Docker container, and the container is removed when the job ends.
- Linux on x64 and arm64.
- github.com.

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
