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

- `tests/fixtures/protocol/`: recorded protocol exchanges between GitHub and two runner clients, one JSON file per request and response. Secrets, account names and ids are replaced with fake values.
- `tools/capture/`: the tools that scrub recorded traffic into these fixtures and check that no recorded value reaches a public file. See [tools/capture/README.md](tools/capture/README.md).

## License

OpenRunner is licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
