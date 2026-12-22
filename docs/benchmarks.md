# Benchmarks

Idle memory usage and workflow compatibility were measured side by side on AlmaLinux arm64 against the official runner (`actions/runner`). Each section names the commit that it was measured against.

## Idle Memory

Both runners served the same three repositories on the same machine, one runner at a time. The official runner (commit `2c08e0f25a4a47d58d3b7a04f70bb13cd84861e6`) needs one installation and one service for each repository, and each service runs two processes: a Node.js service process and `Runner.Listener`. OpenRunner serves the three registrations from one process, with metrics, the web interface and MCP off.

The values are the sums over all processes of a runner, read from `/proc/<pid>/smaps_rollup` and `/proc/<pid>/status` at least 60 seconds after every registration was connected and idle:

| Runner                    | Page cache at the start | Processes | Threads | `Pss` (kB) | `Pss_Anon` (kB) | `Pss_File` (kB) | `Pss_Shmem` (kB) | `VmRSS` (kB) |
|---------------------------|-------------------------|-----------|---------|------------|-----------------|-----------------|------------------|--------------|
| Official `actions/runner` | Emptied                 | 6         | 65      | 272278     | 104336          | 115754          | 52190            | 299072       |
| Official `actions/runner` | Emptied                 | 6         | 64      | 282311     | 103168          | 126806          | 52334            | 314728       |
| Official `actions/runner` | Kept                    | 6         | 68      | 406180     | 102580          | 251845          | 51754            | 462164       |
| Official `actions/runner` | Kept                    | 6         | 68      | 403052     | 103200          | 248083          | 51758            | 449680       |
| OpenRunner                | Emptied                 | 1         | 1       | 5312       | 1060            | 4252            | 0                | 5324         |
| OpenRunner                | Emptied                 | 1         | 1       | 5260       | 1040            | 4220            | 0                | 5272         |
| OpenRunner                | Kept                    | 1         | 1       | 8156       | 1064            | 7092            | 0                | 8168         |
| OpenRunner                | Kept                    | 1         | 1       | 5064       | 1068            | 3996            | 0                | 5076         |
| OpenRunner                | Kept                    | 1         | 1       | 6204       | 1044            | 5160            | 0                | 6216         |

The lowest `Pss` of the official runner is 33 times the highest `Pss` of OpenRunner. The three `Runner.Listener` processes alone, without the Node.js service processes, used between 202547 and 273037 kB `Pss`.

`Pss_Anon` shows private anonymous heap memory. `Pss_File` varies with the Linux page cache.

## Test Repository Workflows

This section was measured against `actions/runner` commit `d1eb12d4b115c301201de27d667284e1a80f2ab5`. All 13 workflows on the test repository produced the same conclusion, outputs, secret masking (`***`), and check-run annotations on both runners. Two additional registrations running from the same OpenRunner process also passed the basic workflow (`14.0s`, `success`).

| Workflow                        | Conclusion  | OpenRunner duration | Official duration | Notes                                                                       |
|---------------------------------|-------------|---------------------|-------------------|-----------------------------------------------------------------------------|
| `basic`                         | `success`   | `15.0s`             | `16.0s`           | Environment, output, `PATH`, annotations                                    |
| `action`                        | `success`   | `14.0s`             | `15.0s`           | Repository checkout archive and directory                                   |
| `secrets`                       | `success`   | `13.0s`             | `14.0s`           | Inline, env, multi-line and `::add-mask::` masking                          |
| `steps`                         | `success`   | `77.0s`             | `77.0s`           | Step ordering, `continue-on-error`, `always()`                              |
| Dependent jobs (`needs`)        | `success`   | `19.0s`             | `19.0s`           | Job `needs` outputs and results                                             |
| `large-log`                     | `success`   | `21.0s`             | `19.0s`           | Multi-line large log stream integrity                                       |
| `container`                     | `success`   | `10.0s`             | `12.0s`           | Job container environment and execution                                     |
| `services`                      | `success`   | `14.0s`             | `16.0s`           | Service container healthcheck and networking                                |
| `docker-build`                  | `success`   | `10.0s`             | `14.0s`           | Building and running a Docker image                                         |
| Composite and container actions | `success`   | `23.0s`             | `75.0s`           | Tool cache, cache action, artifacts, composite, Dockerfile, registry action |
| `cancel`                        | `cancelled` | `17.0s`             | `30.0s`           | Run cancellation and `if: cancelled()`                                      |
| `timeout`                       | `failure`   | `71.0s`             | `83.0s`           | Step timeout error, `failure()`, `always()`, skipped `cancelled()`          |
| `pull-request`                  | `success`   | `10.0s`             | `10.0s`           | Pull request metadata and checkout                                          |

Observed environment differences without functional divergence: the official runner opens a separate pull step for registry container actions whereas OpenRunner pulls inside the action step, and the official runner emits a Node runtime deprecation warning when upgrading action runtimes.

## Production Go Service Repository

Side-by-side workflows of a production Go service repository on AlmaLinux arm64 against `actions/runner` commit `d1eb12d4b115c301201de27d667284e1a80f2ab5`:

| Workflow / Job                   | Conclusion | OpenRunner duration   | Official duration     | Verified results                                                                                                                                        |
|----------------------------------|------------|-----------------------|-----------------------|---------------------------------------------------------------------------------------------------------------------------------------------------------|
| CI / Format, vet, test and build | `success`  | `201.0s` (cold cache) | `167.0s` (warm cache) | Checkout, Go toolchain setup with cache save/restore, `gofmt`, `golangci-lint` (0 issues), `go vet`, unit tests and binary build matched; 0 annotations |
| CI / Image build                 | `success`  | `45.0s` (cold layers) | `24.0s` (warm layers) | Checkout and multi-stage Docker image build matched; 0 annotations                                                                                      |
| Cleanup (dry run) / Caches       | `success`  | `9.0s`                | `9.0s`                | `actions/github-script` dry-run scan (`scanned=5`, `deleted=0`, `kept=5`, `failed=0`) matched                                                           |
| Cleanup (dry run) / Artifacts    | `success`  | `7.0s`                | `8.0s`                | `actions/github-script` dry-run scan (`scanned=0`, `deleted=0`, `kept=0`, `failed=0`) matched                                                           |

Notes: OpenRunner ran first and populated the Go toolchain, linter, and Docker layer caches that the official runner reused on the second run. In the cleanup workflow, OpenRunner ran inside the container whereas the official runner ran on the host.
