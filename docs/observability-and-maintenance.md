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

| Metric | Type | Labels | Description |
| --- | --- | --- | --- |
| `openrunner_registrations_connected` | `gauge` | None | Number of currently connected registrations |
| `openrunner_reconnects_total` | `counter` | None | Total session or poll reconnections across registrations |
| `openrunner_jobs_running` | `gauge` | None | Number of currently executing jobs |
| `openrunner_jobs_total` | `counter` | `result` (`succeeded`, `failed`, `canceled`) | Total completed jobs partitioned by final result |
| `openrunner_job_duration_seconds` | `summary` | None (`_sum`, `_count`) | Execution duration summary across completed jobs in seconds |
| `openrunner_lock_renew_errors_total` | `counter` | None | Total failed job lock renewal attempts |
| `openrunner_crash_cleanups_total` | `counter` | None | Total stale artifacts removed during startup crash cleanup |

### Example Prometheus Scrape Configuration

```yaml
scrape_configs:
  - job_name: openrunner
    static_configs:
      - targets: ["127.0.0.1:9090"]
```

## Startup Crash Cleanup

If the OpenRunner daemon stops unexpectedly while jobs are running, startup crash cleanup runs before registration polling begins:

1. Clears leftover log upload blocks under `<data_dir>/pages`.
2. Scans each configured registration under `<data_dir>/registrations/`:
   - Removes leftover per-registration stale containers and networks when the registration's effective `execution_mode` is `auto` or `container`.
   - Cleans stale `_temp` folders and workspaces under `<data_dir>/_work/<registration>`.
   - Skips Docker entirely for registrations configured with `execution_mode = "host"` and suppresses Docker missing warnings when `execution_mode = "auto"`.
3. Records total cleaned items into `openrunner_crash_cleanups_total`.

## Shared Action and Tool Cache

All registrations sharing a `data_dir` reuse downloaded actions (`<data_dir>/_actions`) and tool caches so multi-registration hosts do not duplicate downloads.

- Controlled by `cache_max_size` (`OPENRUNNER_CACHE_MAX_SIZE`, default `10 GiB`).
- Supports byte integers or size strings (`KB`/`KIB`, `MB`/`MIB`, `GB`/`GIB`, `TB`/`TIB`).
- When usage exceeds `cache_max_size`, OpenRunner evicts the oldest entries to stay within the configured budget.

## Logging and Diagnostics

Control log verbosity with `log_level` (`error`, `warn`, `info`, `debug`, `trace`; default `info`).

=== "Linux (`systemd`)"

    ```sh
    sudo journalctl -u openrunner -f
    sudo journalctl -u openrunner -n 200 --no-pager
    ```

=== "macOS (`LaunchAgent`)"

    ```sh
    tail -f "$HOME/Library/Logs/openrunner/openrunner.out.log" "$HOME/Library/Logs/openrunner/openrunner.err.log"
    ```

### Runner Diagnostic Uploads

When `ACTIONS_RUNNER_DEBUG` is enabled in a workflow or repository variables (`true`), OpenRunner writes worker debug diagnostics and uploads a diagnostic log zip archive in the `Complete runner` step, outputting `Uploading runner diagnostic logs` and `Completed runner diagnostic log upload`.
