# Execution Modes

OpenRunner controls whether jobs execute directly on the host or inside Docker containers through `execution_mode` (`auto`, `host`, or `container`).

## Mode Overview

- **`auto` (default)**: Starts in host execution mode so plain jobs run natively on Linux (`x64`/`arm64`), Apple Silicon macOS (`arm64`), or Windows (`x64`/`arm64`) without needing Docker. If a job defines a `container:`, defines `services:`, or reaches a Docker registry / Dockerfile action step, OpenRunner promotes or runs that container workload through Docker.
- **`host`**: Forces all jobs to execute directly on the host and forbids Docker container execution. Jobs defining `container:` or `services:` fail in the step `Initialize containers`, and Docker/Dockerfile actions fail with an explicit error.
- **`container`**: Always runs jobs inside a Docker container on Linux (`x64`/`arm64`) or macOS (`arm64`). If a job omits `container:`, OpenRunner launches `default_image` (by default the `full` [job image](job-images.md)) and mounts work, workspace, temp, actions, tool cache, and externals directories into the container.

## Decision Matrix

| Job Definition                               | `execution_mode = "auto"`                                                   | `execution_mode = "host"`                                                                                                        | `execution_mode = "container"`               |
|----------------------------------------------|-----------------------------------------------------------------------------|----------------------------------------------------------------------------------------------------------------------------------|----------------------------------------------|
| Plain steps and JavaScript/composite actions | Runs directly on the host                                                   | Runs directly on the host                                                                                                        | Runs in `default_image` container            |
| Job with `container:`                        | Promoted to Docker container                                                | Refused in `Initialize containers`                                                                                               | Runs in specified container                  |
| Job with `services:` (without `container:`)  | Promoted to `default_image` + service containers on a shared Docker network | Refused in `Initialize containers`                                                                                               | Runs in `default_image` + service containers |
| Docker registry or Dockerfile action         | Runs via `docker build` / `docker run`                                      | Refused (`Container action is disabled in host execution mode` on Linux, `Container action is only supported on Linux` on macOS) | Runs as sibling container on Docker socket   |

When `services:` or `container:` runs on Linux, created containers and per-job Docker networks are removed when the job finishes.

!!! note "macOS container behavior"
    Under `auto`, macOS runs plain jobs natively with the `darwin-arm64` Node.js bundle, and runs `container:`, `services:`, and Docker actions through the `docker` CLI, so these jobs need a working Docker on the Mac. Under `host`, `Initialize containers` fails with `Container operations are only supported on Linux runners`, and a Docker action fails with `Container action is only supported on Linux`.

!!! note "Windows container behavior"
    Windows runs plain jobs on the machine. It refuses `container:`, `services:`, and Docker actions in every mode with the same two errors, also when Docker is installed. With `execution_mode = "container"` every job fails, so keep `auto` or `host`. A `run` step can still call `docker` itself.

## Running Without Docker

If Docker is not installed on the host:

- Keep the default `execution_mode = "auto"` or set `execution_mode = "host"`.
- Startup crash cleanup skips Docker container/network queries when all registrations use `host` mode, and treats Docker absence silently in `auto` mode.
- Any job that does not declare `container:`, `services:`, or Docker actions runs normally on the host without Docker.
- Only jobs that actually request containers fail if Docker is unavailable in `PATH`.

## `sudo` in Host Jobs

Host jobs run as the `openrunner` user. Under the shipped `systemd` unit, `sudo` fails and system paths such as `/usr` are read-only, so steps that install packages on the host fail. Install with `deploy/install.sh --host-sudo` to allow `sudo` (see [Host Jobs with `sudo`](installation.md#host-jobs-with-sudo)), or run such jobs in a container.

## Open Files Limit in Host Jobs

`systemd` and `launchd` start a service with a low soft limit for open files (1024 and 256). At the start, OpenRunner raises its own soft limit to the hard limit, on macOS to at most 10240. Host jobs inherit this value. To give them fewer or more files on Linux, set `LimitNOFILE=` in a drop-in of the unit. The limits of a container come from the Docker daemon.

## Processes That a Host Job Leaves Running

At the end of a job, `Complete job` prints `Cleaning up orphan processes` and ends the programs that the job started on the host and that still run, for example a test server in the background. A cancelled job does the same. The log shows each ended program as `Terminate orphan process: pid (<pid>) (<name>)`. OpenRunner gives each job its own ID in the environment variable `RUNNER_TRACKING_ID` and ends only the processes with this ID, so programs of other jobs continue to run.

To keep a program after the job, start it with an empty ID:

```yaml
- run: RUNNER_TRACKING_ID="" ./server > server.log 2>&1 &
```

macOS does not show the environment of its own programs, such as `/bin/bash` and `/bin/sleep`. OpenRunner does not find these programs, and they continue to run.

## Tool Cache Owner

Container jobs mount the shared tool cache at `/__t`. Images such as `ubuntu:24.04` run as `root`, so actions such as `actions/setup-go` write `root`-owned entries into the cache. On Linux, when the service does not run as `root`, `Stop containers` gives these entries back to the service user before it removes the job container. It prints `Restore tool cache owner: /__t` and runs `find "$1" ! -user "$2" -exec chown -h "$2:$3" {} +` as `root` in the job container. A non-zero exit code is a warning and does not fail the job. Startup crash cleanup repairs entries that a stopped service left behind (see [Startup Crash Cleanup](observability-and-maintenance.md#startup-crash-cleanup)).

## Automatic Node.js `externals` Provisioning

OpenRunner downloads and verifies pinned Node.js runtimes automatically into `<data_dir>/externals` when executing JavaScript actions or JavaScript hooks:

| Execution Target                        | `externals` Directory | Source Architecture / Libc                                                    |
|-----------------------------------------|-----------------------|-------------------------------------------------------------------------------|
| Linux `glibc` host or container         | `node24`              | Linux `x64` / `arm64` official glibc build                                    |
| Linux `musl` (Alpine) host or container | `node24_alpine`       | Linux `x64` / `arm64` musl build (includes pinned `libgcc_s.so.1` on `arm64`) |
| Apple Silicon macOS host                | `node24_darwin`       | macOS `darwin-arm64` official build                                           |
| Windows host                            | `node24`              | Windows `x64` / `arm64` official build                                        |

OpenRunner looks for `/lib/ld-musl-*.so.1` on the host or inside the running container to tell `musl` from `glibc`, verifies SHA-256 checksums of the downloaded archives, and caches them under `<data_dir>/externals/<dir_name>`.

Every JavaScript action runs on Node.js 24. An action whose `action.yml` names `node12`, `node16`, or `node20` runs on Node.js 24 too, and no variable selects an older version. If such an action fails, use a newer version of the action.

Set `ACTIONS_RUNNER_DISABLE_NODE_MAGLEV` to `true` in a workflow or in the service environment to turn off the V8 Maglev compiler for JavaScript actions.

## Mixing Modes Per Registration

Assign stricter isolation to public or untrusted repositories while keeping fast host execution for trusted internal repositories:

```toml
execution_mode = "auto"

[registrations.public-ci]
execution_mode = "container"
cpus = 2
memory = "4GB"

[registrations.trusted-deploy]
execution_mode = "host"
```
