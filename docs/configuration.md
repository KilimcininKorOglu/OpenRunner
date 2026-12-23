# Configuration

OpenRunner loads settings from a TOML configuration file and environment variables.

## Configuration File Path and Precedence

- **Linux (`systemd`) default**: `/etc/openrunner/config.toml`
- **macOS (`LaunchAgent`) default**: `$HOME/.config/openrunner/config.toml` (passed via `OPENRUNNER_CONFIG`)
- **Custom path**: Set `OPENRUNNER_CONFIG=/path/to/config.toml`

If the config file does not exist (and `OPENRUNNER_CONFIG` was not explicitly pointed at a missing file), OpenRunner uses built-in defaults. Unknown TOML keys are ignored so configuration files written for newer releases continue to load.

Every TOML key can be overridden by an uppercase environment variable named `OPENRUNNER_<KEY>`. Environment variables always override the TOML file.

## Global Settings

| TOML Key                      | Environment Variable                     | Default                                                              | Valid Values and Constraints                                                                                                                                                                              |
|-------------------------------|------------------------------------------|----------------------------------------------------------------------|-----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `data_dir`                    | `OPENRUNNER_DATA_DIR`                    | `/var/lib/openrunner`                                                | Absolute path holding `versions/`, `registrations/`, `work/`, `cache/` (`actions/` and `tools/`), `externals/`, `history/`, and `pages/` (`deploy/install-macos.sh` sets `$HOME/.local/share/openrunner`) |
| `execution_mode`              | `OPENRUNNER_EXECUTION_MODE`              | `auto`                                                               | `auto`, `host`, or `container`                                                                                                                                                                            |
| `default_image`               | `OPENRUNNER_DEFAULT_IMAGE`               | `ubuntu:24.04`                                                       | Image for `container`-mode or service-only jobs with no `container:` key; non-empty, no spaces, tabs, double quotes, or leading `-`                                                                       |
| `label`                       | `OPENRUNNER_LABEL`                       | `openrunner`                                                         | Non-empty system label added to registrations; max 256 UTF-16 code units, no commas or surrounding spaces                                                                                                 |
| `log_level`                   | `OPENRUNNER_LOG_LEVEL`                   | `info`                                                               | `error`, `warn`, `info`, `debug`, or `trace`                                                                                                                                                              |
| `log_format`                  | `OPENRUNNER_LOG_FORMAT`                  | `text`                                                               | `text`, or `json` for [one JSON object per line](observability-and-maintenance.md#json-format)                                                                                                            |
| `cache_max_size`              | `OPENRUNNER_CACHE_MAX_SIZE`              | `10 GiB`                                                             | Non-negative integer byte count or size string (`B`, `KB`/`KIB`, `MB`/`MIB`, `GB`/`GIB`, `TB`/`TIB`)                                                                                                      |
| `max_concurrent_jobs`         | `OPENRUNNER_MAX_CONCURRENT_JOBS`         | `0`                                                                  | Jobs that may run at the same time on the whole server, over all registrations; `0` is [no limit](#limiting-the-jobs-of-the-server)                                                                       |
| `min_free_disk`               | `OPENRUNNER_MIN_FREE_DISK`               | `0`                                                                  | Free disk space that a [new job needs](#limiting-the-jobs-of-the-server), in the same form as `cache_max_size`; `0` turns the check off                                                                   |
| `fork_pull_requests_disabled` | `OPENRUNNER_FORK_PULL_REQUESTS_DISABLED` | `[]`                                                                 | Array of registration names in TOML, or comma-separated names in env (empty env clears the list)                                                                                                          |
| `metrics_listen`              | `OPENRUNNER_METRICS_LISTEN`              | Disabled                                                             | `ip:port` socket address (for example `127.0.0.1:9090` or `[::1]:9100`); empty disables `/metrics`                                                                                                        |
| `web_listen`                  | `OPENRUNNER_WEB_LISTEN`                  | Disabled                                                             | Loopback `ip:port` of the [web interface and the MCP server](web-interface.md), for example `127.0.0.1:8090`; needs a login or an MCP token; empty turns both off                                         |
| `web_url`                     | `OPENRUNNER_WEB_URL`                     | None                                                                 | `https://` address of the reverse proxy in front of the web interface, without a path                                                                                                                     |
| `web_admin_user`              | `OPENRUNNER_WEB_ADMIN_USER`              | None                                                                 | Username for the web interface                                                                                                                                                                            |
| `web_admin_password_hash`     | `OPENRUNNER_WEB_ADMIN_PASSWORD_HASH`     | None                                                                 | Value that [`openrunner web-password`](cli.md#openrunner-web-password) prints                                                                                                                             |
| `mcp_token_hash`              | `OPENRUNNER_MCP_TOKEN_HASH`              | None                                                                 | Value that [`openrunner mcp-token`](cli.md#openrunner-mcp-token) prints                                                                                                                                   |
| `history_max_days`            | `OPENRUNNER_HISTORY_MAX_DAYS`            | `90`                                                                 | Days that an ended job stays in the [job history](observability-and-maintenance.md#job-history), `1` to `36500`                                                                                           |
| `history_max_size`            | `OPENRUNNER_HISTORY_MAX_SIZE`            | `5 GiB`                                                              | Size limit of the job history, in the same form as `cache_max_size`                                                                                                                                       |
| `reported_version`            | `OPENRUNNER_REPORTED_VERSION`            | `"3.0.0"`                                                            | `MAJOR.MINOR.PATCH` version string sent in protocol registration messages                                                                                                                                 |
| `auto_update`                 | `OPENRUNNER_AUTO_UPDATE`                 | `false`                                                              | `true` or `false`; `true` [installs new versions without a request](updating-and-troubleshooting.md#automatic-updates)                                                                                    |
| `update_url`                  | `OPENRUNNER_UPDATE_URL`                  | `https://api.github.com/repos/KilimcininKorOglu/OpenRunner/releases` | Base `https://` URL without query string or fragment                                                                                                                                                      |
| `bin_link`                    | `OPENRUNNER_BIN_LINK`                    | `/usr/local/bin/openrunner`                                          | Non-root absolute symlink path replaced by `openrunner update` (`deploy/install-macos.sh` sets `$HOME/.local/bin/openrunner`)                                                                             |

## Per-Registration Overrides

You can restrict container CPU and memory resources or override `execution_mode` for individual registrations using `[registrations.<name>]` sections in `config.toml`:

```toml
[registrations.repo-a]
execution_mode = "host"

[registrations.org-ci]
execution_mode = "container"
cpus = 2
memory = "4GB"
```

Constraints for resource limits:

- `cpus`: Positive integer, float, or decimal string (passed to `docker create --cpus`).
- `memory`: Positive number with unit suffix (`B`, `K`/`KB`/`KIB`, `M`/`MB`/`MIB`, `G`/`GB`/`GIB`, `T`/`TB`/`TIB`; passed to `docker create --memory`).
- `execution_mode`: `auto`, `host`, or `container`.

When using environment variables instead of TOML:

- `OPENRUNNER_REGISTRATION_LIMITS="<reg>:cpus=<n>;memory=<size>,<reg2>:memory=<size>"`
- `OPENRUNNER_REGISTRATION_EXECUTION_MODES="<reg>=<auto|host|container>,<reg2>=host"`

Setting either environment variable replaces all matching entries from `config.toml` (an empty value clears the map).

## Limiting the Jobs of the Server

Two settings decide whether the service takes a new job. Both are off by default:

```toml
max_concurrent_jobs = 2
min_free_disk = "10GB"
```

- **`max_concurrent_jobs`** is one limit for the whole server. The jobs of all registrations count together. With the value `2` and 46 registrations, two jobs run at the same time and the others wait. Without a limit, each registration runs one job at a time.
- **`min_free_disk`** stops new jobs while a disk has less free space than this value. The service looks at the disk of `data_dir` and at the disk where Docker keeps its images. When Docker does not answer, it looks only at the disk of `data_dir`. It looks every 5 seconds and before each job. Running jobs go on, and the service deletes nothing to get the space back.

A job that has to wait stays in the queue of GitHub:

- GitHub shows the job as **Queued**. GitHub ends a job that [stays in the queue for more than 24 hours](https://docs.github.com/en/actions/reference/limits).
- A registration that waits longer than 30 seconds closes its connection. GitHub then shows it as **Offline** after about one minute. When a new job can run, the registration connects again and gets the waiting job within a few seconds. Each such wait costs a few short requests to GitHub for each registration without a job.
- With an organization or enterprise registration, GitHub can give the job to another idle runner that has the same labels.
- The waiting jobs of different registrations have no fixed order.
- [`openrunner status`](cli.md#openrunner-status), the web interface, and the MCP server show the waiting registrations and the reason. The service log also names a disk that has too little space.

You can change both settings without a restart, for example with [`openrunner set`](cli.md#openrunner-set). A lower limit does not stop a running job.

## Applying Changes to a Running Service

A running service checks its config file every 5 seconds. It reads a changed file as soon as the file stays unchanged for one second. To apply a change at once, run [`openrunner reload`](cli.md#openrunner-reload). [`openrunner set`](cli.md#openrunner-set) changes a setting and applies it in one step.

- **Applied without a restart**: `default_image`, `execution_mode`, `fork_pull_requests_disabled`, `max_concurrent_jobs`, `min_free_disk`, `cache_max_size`, `history_max_days`, `history_max_size`, `log_level`, `log_format`, `auto_update`, `update_url`, `web_url`, `web_admin_user`, `web_admin_password_hash`, `mcp_token_hash`, and all `[registrations.<name>]` sections. Jobs that start after the reload use the new values. A running job keeps the values it started with, except for the shared `cache_max_size`. A changed `log_level` or `log_format` holds for the next line of the service log. When `auto_update` is turned on, the service looks for a new version at once. A changed `update_url` holds for the next look for a new version and the next update. A changed username or password ends every open session of the web interface.
- **Applied after a restart**: `data_dir`, `bin_link`, `metrics_listen`, `web_listen`, `reported_version`, and every environment variable. The service log names a changed key of this group.
- **Read when a registration is added**: `label`. The next `openrunner configure`, or the next registration added in the web interface, uses the new value.

If the changed file has an error, or if it was deleted, the service writes the error to its log and keeps all old settings.

### Adding and Removing Registrations

A running service checks `<data_dir>/registrations/` at the same times as its config file. `openrunner configure` and `openrunner remove` therefore need no restart:

- **Added**: The service cleans up what an earlier registration of the same name left and then starts to take jobs for the new one.
- **Replaced** (`configure --replace`): The old registration takes no new job. The new one starts after the running job of the old one.
- **Removed**: The registration takes no new job and ends after its running job. The other registrations are not affected.
- **Failed**: The service writes the error to its log and tries the registration again every minute. It reads the files of the registration again each time. The other registrations are not affected.

When no registration is left, the service stays up and waits for the next one. A service that starts without a registration does the same. There is one exception: when an ephemeral registration has run its job and there is no other registration at that moment, the process ends.

## Example `config.toml`

```toml
data_dir = "/var/lib/openrunner"
bin_link = "/usr/local/bin/openrunner"
execution_mode = "auto"
default_image = "ubuntu:24.04"
label = "openrunner"
log_level = "info"
log_format = "text"
auto_update = false
max_concurrent_jobs = 4
min_free_disk = "10GB"
cache_max_size = "10GB"
fork_pull_requests_disabled = ["public-repo"]
metrics_listen = "127.0.0.1:9090"

[registrations.public-repo]
execution_mode = "container"
cpus = "2"
memory = "4GB"

[registrations.internal-mac]
execution_mode = "host"
```

## HTTP Proxy Support

OpenRunner reads standard proxy environment variables when present:

- `https_proxy` or `HTTPS_PROXY`
- `http_proxy` or `HTTP_PROXY`
- `no_proxy` or `NO_PROXY`

Lowercase variable names take precedence over uppercase names when both are set. Loopback addresses always bypass the proxy, and proxy credentials in URLs are masked in logs. `ALL_PROXY` / `all_proxy` is intentionally ignored.

## HTTP Retry and Timeout Tuning

OpenRunner honors the official runner HTTP tuning variables on runner, broker, and results requests:

| Environment Variable                 | Range           | Default | Purpose                              |
|--------------------------------------|-----------------|---------|--------------------------------------|
| `GITHUB_ACTIONS_RUNNER_HTTP_RETRY`   | `3` to `10`     | `3`     | Retry count on transient HTTP errors |
| `GITHUB_ACTIONS_RUNNER_HTTP_TIMEOUT` | `100` to `1200` | `100`   | Request timeout in seconds           |
