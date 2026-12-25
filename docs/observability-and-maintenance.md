# Observability and Maintenance

OpenRunner exposes Prometheus metrics over HTTP, cleans up stale job artifacts on startup, manages shared action/tool caches, and integrates with system service logs.

## Prometheus `/metrics` Endpoint

Set `metrics_listen` in `config.toml` (or `OPENRUNNER_METRICS_LISTEN`) to expose Prometheus text exposition format `0.0.4` on `/metrics`:

```toml
metrics_listen = "127.0.0.1:9090"
```

Server limits and behavior:

- Responds to `GET /metrics` over HTTP/1.1 (`Content-Type: text/plain; version=0.0.4; charset=utf-8`).
- Uses a 5-second read timeout and an 8 KiB maximum request header limit.
- Recommended binding is loopback (`127.0.0.1` or `[::1]`) unless protected by a local firewall or reverse proxy.
- Leaving `metrics_listen` unset or empty disables the listener completely.

### Exported Metrics

| Metric                               | Type      | Labels                                       | Description                                                 |
|--------------------------------------|-----------|----------------------------------------------|-------------------------------------------------------------|
| `openrunner_registrations_connected` | `gauge`   | None                                         | Number of currently connected registrations                 |
| `openrunner_reconnects_total`        | `counter` | None                                         | Total session or poll reconnections across registrations    |
| `openrunner_jobs_running`            | `gauge`   | None                                         | Number of currently executing jobs                          |
| `openrunner_jobs_total`              | `counter` | `result` (`succeeded`, `failed`, `canceled`) | Total completed jobs partitioned by final result            |
| `openrunner_job_duration_seconds`    | `summary` | None (`_sum`, `_count`)                      | Execution duration summary across completed jobs in seconds |
| `openrunner_lock_renew_errors_total` | `counter` | None                                         | Total failed job lock renewal attempts                      |
| `openrunner_crash_cleanups_total`    | `counter` | None                                         | Total stale artifacts removed during startup crash cleanup  |

### Example Prometheus Scrape Configuration

```yaml
scrape_configs:
  - job_name: openrunner
    static_configs:
      - targets: ["127.0.0.1:9090"]
```

## Startup Crash Cleanup

If the OpenRunner daemon stops unexpectedly while jobs are running, startup crash cleanup runs before registration polling begins:

1. Clears leftover log upload blocks under `<data_dir>/pages` and incomplete uploads under `<data_dir>/actions-cache/uploads`. Removes the directories `node20`, `node20_alpine`, and `node20_darwin` under `<data_dir>/externals`, because no action uses these runtimes any more. A directory that cannot be removed prints a startup warning.
2. Scans each configured registration under `<data_dir>/registrations/`:
   - Removes leftover per-registration stale containers and networks when the registration's effective `execution_mode` is `auto` or `container`.
   - Cleans stale `_temp` folders and workspaces under `<data_dir>/work/<registration>`.
   - Skips Docker entirely for registrations configured with `execution_mode = "host"` and suppresses Docker missing warnings when `execution_mode = "auto"`.
3. On Linux, when the service does not run as `root`, scans the tool cache once. If an entry belongs to another user, it runs a `docker run --rm --user 0` container of `default_image` that mounts the tool cache at `/__t` and gives those entries back to the service user. Each of these cases prints a startup warning: Docker is missing, `default_image` is empty, the container exits with a non-zero code, or an entry still belongs to another user after the container. The repair does not count toward `openrunner_crash_cleanups_total`.
4. Records total cleaned items into `openrunner_crash_cleanups_total`.

On a host with a large tool cache, these steps can take minutes. The log says when step 2 begins. The web interface, the MCP server, and `/metrics` already answer meanwhile, and each registration shows as starting. No job is taken until the last step ends. A stop does not wait for the cleanup, and the next start does it again. A repair container that runs at that moment finishes its work and removes itself.

A registration that is added while the service runs gets step 2 before its polling begins, and its cleaned items count toward the same metric. Steps 1 and 3 run only at startup, because running jobs use the log blocks and the tool cache.

## Shared Action and Tool Cache

All registrations sharing a `data_dir` reuse downloaded actions (`<data_dir>/cache/actions`) and tool caches (`<data_dir>/cache/tools`) so multi-registration hosts do not duplicate downloads.

- Controlled by `cache_max_size` (`OPENRUNNER_CACHE_MAX_SIZE`, default `10 GiB`).
- Supports byte integers or size strings (`KB`/`KIB`, `MB`/`MIB`, `GB`/`GIB`, `TB`/`TIB`).
- When usage exceeds `cache_max_size`, OpenRunner evicts the oldest entries to stay within the configured budget.
- An entry that eviction cannot delete stays in the size total, and eviction goes on with the next entry. With step debug logging on (`ACTIONS_STEP_DEBUG`), the job log shows the debug line `cache entries could not be removed: <paths>`.
- Container jobs can write `root`-owned entries into the tool cache. OpenRunner gives them back to the service user so eviction can delete them (see [Tool Cache Owner](execution-modes.md#tool-cache-owner)).

The caches of `actions/cache` and similar tools are not in this directory. They stay at GitHub, or on this server with the [local cache server](configuration.md#keeping-the-dependency-caches-on-the-server), which has its own size limit.

## Docker Images

Before a job starts, OpenRunner asks the registry for a newer version of each image that the job uses. This covers the job container, `services:`, and the images of Docker actions. Without a newer version nothing is downloaded.

When a newer version arrives, Docker keeps the old one without a tag, and it takes disk space. OpenRunner removes that old version after the job:

- Only an image that a job used before is removed. An old version that was there before OpenRunner used the image for the first time stays.
- An old version that still has a tag stays.
- Docker refuses to remove an image that a running or a stopped container uses. OpenRunner tries again after the next job in a container.
- The service log names each removed image. The job log does not change.

`<data_dir>/job-images.json` keeps which images the jobs used. OpenRunner removes no image that has no newer version, also when no job has used it for a long time. To remove such an image, use `docker image rm`.

## Job History

While `web_listen` is set, the service keeps the step logs, the step summaries, and a record of each job under `<data_dir>/history/`. The [web interface and the MCP server](web-interface.md) read the jobs from there. Without `web_listen`, no new job is kept. A process that runs with `--jitconfig` keeps no history.

- `history_max_days` (default `90`) and `history_max_size` (default `5 GiB`) limit the history. The oldest jobs leave it first, and a running job is never removed.
- The service removes old jobs at its start, once a day, and after each job. It also does this while `web_listen` is unset.
- Secrets are masked in the kept logs in the same way as in the logs on GitHub.

## Logging and Diagnostics

`log_level` sets which lines the service writes to its log. Each level also writes the lines of the levels above it in this table. The default is `info`.

| Level   | Lines                                                                                                                                      |
|---------|--------------------------------------------------------------------------------------------------------------------------------------------|
| `error` | The service gave up an operation, for example a job, a registration, or a reload                                                           |
| `warn`  | An operation failed, and the service tries it again or continues without it. The first failed connection to GitHub is a line of this level |
| `info`  | The start and the result of each job, the connection to GitHub, and changed settings and registrations                                     |
| `debug` | The number and the type of each message from GitHub, each further failed connection attempt, and each failed renewal of a job lock         |
| `trace` | Each poll that brought no message and each successful renewal of a job lock                                                                |

`error` and `warn` lines go to standard error, all other lines go to standard output. No level writes tokens or the content of a message. The setting does not change the job logs or the output of the other `openrunner` commands.

=== "Linux (`systemd`)"

    ```sh
    sudo journalctl -u openrunner -f
    sudo journalctl -u openrunner -n 200 --no-pager
    ```

=== "macOS (`LaunchAgent`)"

    ```sh
    tail -f "$HOME/Library/Logs/openrunner/openrunner.out.log" "$HOME/Library/Logs/openrunner/openrunner.err.log"
    ```

=== "Windows"

    ```powershell
    Get-Content C:\ProgramData\openrunner\logs\openrunner.log -Encoding UTF8 -Tail 200 -Wait
    ```

    All lines go to this file. At 10 MiB it becomes `openrunner.old.log`, which replaces the one before it, and a new file starts.

### JSON Format

`log_format = "json"` writes each line of the service log as one JSON object, for log collectors such as Loki, Vector, and Elasticsearch. The default is `text`. A change holds for the next line, without a restart.

```json
{"timestamp":"2026-01-15T10:30:00.123Z","level":"info","registration":"repo-a","job":"build","message":"Running job: build"}
{"timestamp":"2026-01-15T10:31:42.456Z","level":"info","registration":"repo-a","job":"build","result":"Succeeded","message":"Job build completed with result: Succeeded"}
```

| Field          | Value                                                                                                                                                     |
|----------------|-----------------------------------------------------------------------------------------------------------------------------------------------------------|
| `timestamp`    | The time of the line in UTC, with milliseconds                                                                                                            |
| `level`        | `error`, `warn`, `info`, `debug`, or `trace`                                                                                                              |
| `registration` | The name of the registration. A line about the whole service does not have this field                                                                     |
| `job`          | The name of the job. Only the line about its start and the line about its result have this field                                                          |
| `result`       | The result of the job: `Succeeded`, `SucceededWithIssues`, `Failed`, `Canceled`, `Skipped`, or `Abandoned`. Only the line about the result has this field |
| `message`      | The text of the line, the same as in the `text` format but without the registration name in front                                                         |

A job that is canceled before its steps start has no line about a result.

The service can use the format only after it has read its settings. If it cannot read the config file or a value in it is not valid, it writes that error as plain text and stops.

With `systemd`, this command shows only the JSON objects. `-o cat` leaves out the prefix of the journal. The `_SYSTEMD_UNIT` filter leaves out the plain text lines that `systemd` itself writes when the service starts and stops, which `-u openrunner` would show:

```sh
sudo journalctl _SYSTEMD_UNIT=openrunner.service -o cat -f
```

### Runner Diagnostic Uploads

When `ACTIONS_RUNNER_DEBUG` is enabled in a workflow or repository variables (`true`), OpenRunner writes worker debug diagnostics and uploads a diagnostic log zip archive in the `Complete runner` step, outputting `Uploading runner diagnostic logs` and `Completed runner diagnostic log upload`.
