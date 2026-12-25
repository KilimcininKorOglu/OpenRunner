# Configuration

OpenRunner loads settings from a TOML configuration file and environment variables.

## Configuration File Path and Precedence

- **Linux (`systemd`) default**: `/etc/openrunner/config.toml`
- **macOS (`LaunchAgent`) default**: `$HOME/.config/openrunner/config.toml` (passed via `OPENRUNNER_CONFIG`)
- **Windows default**: `C:\ProgramData\openrunner\config.toml`. The default `data_dir` is `C:\ProgramData\openrunner`, and the default `bin_link` is `C:\ProgramData\openrunner\versions\current\openrunner.exe`. Write paths in single quotes, because TOML reads `\` in double quotes as an escape character. Environment variables of the service are in the value `Environment` of the registry key `HKLM\SYSTEM\CurrentControlSet\Services\openrunner`.
- **Custom path**: Set `OPENRUNNER_CONFIG=/path/to/config.toml`

If the config file does not exist (and `OPENRUNNER_CONFIG` was not explicitly pointed at a missing file), OpenRunner uses built-in defaults. Unknown TOML keys are ignored so configuration files written for newer releases continue to load.

Every TOML key can be overridden by an uppercase environment variable named `OPENRUNNER_<KEY>`. Environment variables always override the TOML file.

## Global Settings

| TOML Key                      | Environment Variable                     | Default                                                              | Valid Values and Constraints                                                                                                                                                                              |
|-------------------------------|------------------------------------------|----------------------------------------------------------------------|-----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `data_dir`                    | `OPENRUNNER_DATA_DIR`                    | `/var/lib/openrunner`                                                | Absolute path holding `versions/`, `registrations/`, `work/`, `cache/` (`actions/` and `tools/`), `externals/`, `history/`, and `pages/` (`deploy/install-macos.sh` sets `$HOME/.local/share/openrunner`) |
| `execution_mode`              | `OPENRUNNER_EXECUTION_MODE`              | `auto`                                                               | `auto`, `host`, or `container`                                                                                                                                                                            |
| `default_image`               | `OPENRUNNER_DEFAULT_IMAGE`               | `ghcr.io/kilimcininkoroglu/openrunner-job:full`                      | Image for `container`-mode or service-only jobs with no `container:` key (see [Job Images](job-images.md)); non-empty, no spaces, tabs, double quotes, or leading `-`                                     |
| `label`                       | `OPENRUNNER_LABEL`                       | `openrunner`                                                         | Non-empty system label added to registrations; max 256 UTF-16 code units, no commas or surrounding spaces                                                                                                 |
| `log_level`                   | `OPENRUNNER_LOG_LEVEL`                   | `info`                                                               | `error`, `warn`, `info`, `debug`, or `trace`                                                                                                                                                              |
| `log_format`                  | `OPENRUNNER_LOG_FORMAT`                  | `text`                                                               | `text`, or `json` for [one JSON object per line](observability-and-maintenance.md#json-format)                                                                                                            |
| `cache_max_size`              | `OPENRUNNER_CACHE_MAX_SIZE`              | `10 GiB`                                                             | Non-negative integer byte count or size string (`B`, `KB`/`KIB`, `MB`/`MIB`, `GB`/`GIB`, `TB`/`TIB`)                                                                                                      |
| `cache_server`                | `OPENRUNNER_CACHE_SERVER`                | `false`                                                              | `true` or `false`; `true` [keeps the caches of `actions/cache` and similar tools on this server](#keeping-the-dependency-caches-on-the-server)                                                            |
| `cache_server_max_size`       | `OPENRUNNER_CACHE_SERVER_MAX_SIZE`       | `20 GiB`                                                             | Size limit of these caches for all repositories together, in the same form as `cache_max_size`                                                                                                            |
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
| `github_app_sync`             | `OPENRUNNER_GITHUB_APP_SYNC`             | `true`                                                               | `true` or `false`; `false` stops the service from adding and removing registrations for the repositories of its [GitHub App](github-app.md)                                                               |
| `update_url`                  | `OPENRUNNER_UPDATE_URL`                  | `https://api.github.com/repos/KilimcininKorOglu/OpenRunner/releases` | Base `https://` URL without query string or fragment                                                                                                                                                      |
| `bin_link`                    | `OPENRUNNER_BIN_LINK`                    | `/usr/local/bin/openrunner`                                          | Non-root absolute symlink path replaced by `openrunner update` (`deploy/install-macos.sh` sets `$HOME/.local/bin/openrunner`)                                                                             |

## Per-Registration Overrides

You can restrict container CPU and memory resources or override `execution_mode`, `cache_server` and environment variables for individual registrations using `[registrations.<name>]` sections in `config.toml`:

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
- `cache_server`: `true` or `false`, for the [local cache server](#keeping-the-dependency-caches-on-the-server).
- `extra_env`: [environment variables for the jobs](#environment-variables-for-the-jobs-of-one-registration) of the registration.

When using environment variables instead of TOML:

- `OPENRUNNER_REGISTRATION_LIMITS="<reg>:cpus=<n>;memory=<size>,<reg2>:memory=<size>"`
- `OPENRUNNER_REGISTRATION_EXECUTION_MODES="<reg>=<auto|host|container>,<reg2>=host"`
- `OPENRUNNER_REGISTRATION_CACHE_SERVERS="<reg>=<true|false>,<reg2>=false"`
- `OPENRUNNER_REGISTRATION_EXTRA_ENV='{"<reg>":{"<NAME>":"<value>"}}'` (JSON, so a value can hold any character of a path or a list)

Setting one of these environment variables replaces all matching entries from `config.toml` (an empty value clears the map).

### Environment Variables for the Jobs of One Registration

The jobs get the environment of the service. `extra_env` changes it for the jobs of one registration, as the `.env` file of the official runner does for its runner:

```toml
[registrations.repo-a.extra_env]
LANG = "C.UTF-8"
JAVA_HOME = "/opt/jdk"
DEBUG = ""
ACTIONS_RUNNER_HOOK_JOB_STARTED = "/opt/hooks/repo-a.sh"
```

- A value replaces the value that the service has for the same name. An empty value removes the variable from the jobs.
- The variables go to the steps and actions that run on the host, and to the [job hooks](security-and-hooks.md#job-lifecycle-hooks). Steps inside a container do not get them. Use `env:` in the workflow for these steps.
- A value under `env:` in the workflow wins over `extra_env`.
- Only the jobs get the variables. The settings of the service itself, such as its proxy, still come from the environment of the service.
- Each value is one line of text. OpenRunner sets `RUNNER_TRACKING_ID` itself, so a value for it has no effect.

The values are not secret. They are not masked in the job logs, and everyone who can open the web interface or has the MCP token can read and change them. Keep tokens and passwords in the secrets of GitHub.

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

## Keeping the Dependency Caches on the Server

`actions/cache`, `setup-node`, `setup-go`, Docker builds with `type=gha`, and similar tools normally store their caches at GitHub. OpenRunner can keep these caches on the disk of the server instead. The workflows stay as they are. The local cache server is off by default:

```toml
cache_server = true
cache_server_max_size = "20GB"

[registrations.repo-a]
cache_server = false
```

- **`cache_server`** turns the local cache server on for the jobs of all registrations. A registration with its own value uses that value. In the example, the jobs of `repo-a` keep their caches at GitHub.
- **`cache_server_max_size`** is one limit for the caches of all repositories together. When a new cache needs space, the caches that were not used for the longest time go first. A cache that is larger than the limit is not saved.

The two places do not share their caches:

- After you turn the local cache server on or off, the first jobs find no cache and make a new one.
- Each server has its own caches. A repository whose jobs run on several servers, or also on machines of GitHub, has separate caches in each place.
- The cache list of the repository on GitHub does not show the local caches.

The access rules of GitHub stay in force. A job reads the caches of its own branch and of the default branch, and a pull request cannot write the caches of the default branch. Each repository sees only its own caches.

The local cache server is not reachable from other machines. It listens on the bridge address of Docker (`172.17.0.1` on most servers) or, without Docker and on macOS, on `127.0.0.1`. The system chooses the port. Every process and container on the server can connect to the port, but only an address with the secret of a running job opens it. Each job gets its own secret. The secret ends with the job, and the job log masks it. A firewall on the server must let containers reach the bridge address.

In these cases a job uses the caches at GitHub although `cache_server` is on:

- The server cannot start, for example because Docker does not answer, or GitHub gave the job no cache permissions. The service log shows a warning that begins with `The job does not use the local cache server`.
- The process runs with `--jitconfig`.

On macOS, a Docker build with `type=gha` in a job that runs on the host cannot reach the local cache server, because the build runs in the virtual machine of Docker. Set `cache_server = false` for a registration with such builds.

The caches are in `<data_dir>/actions-cache/`. They stay there when you turn the local cache server off. To delete them, stop the service and remove this directory.

## Applying Changes to a Running Service

A running service checks its config file every 5 seconds. It reads a changed file as soon as the file stays unchanged for one second. To apply a change at once, run [`openrunner reload`](cli.md#openrunner-reload). [`openrunner set`](cli.md#openrunner-set) changes a setting and applies it in one step.

- **Applied without a restart**: `default_image`, `execution_mode`, `fork_pull_requests_disabled`, `max_concurrent_jobs`, `min_free_disk`, `cache_max_size`, `cache_server`, `cache_server_max_size`, `history_max_days`, `history_max_size`, `log_level`, `log_format`, `auto_update`, `github_app_sync`, `update_url`, `web_url`, `web_admin_user`, `web_admin_password_hash`, `mcp_token_hash`, and all `[registrations.<name>]` sections. Jobs that start after the reload use the new values. A running job keeps the values it started with, except for the shared limits `cache_max_size` and `cache_server_max_size`. A changed `log_level` or `log_format` holds for the next line of the service log. When `auto_update` is turned on, the service looks for a new version at once. A changed `update_url` holds for the next look for a new version and the next update. A changed username or password ends every open session of the web interface.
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
default_image = "ghcr.io/kilimcininkoroglu/openrunner-job:full"
label = "openrunner"
log_level = "info"
log_format = "text"
auto_update = false
max_concurrent_jobs = 4
min_free_disk = "10GB"
cache_max_size = "10GB"
cache_server = true
cache_server_max_size = "20GB"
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

Lowercase variable names take precedence over uppercase names when both are set. Loopback addresses always bypass the proxy, and proxy credentials in URLs are masked in logs. A job that uses the [local cache server](#keeping-the-dependency-caches-on-the-server) gets the address of that server in its `no_proxy`. `ALL_PROXY` / `all_proxy` is intentionally ignored.

## HTTP Retry and Timeout Tuning

OpenRunner honors the official runner HTTP tuning variables on runner, broker, and results requests:

| Environment Variable                 | Range           | Default | Purpose                              |
|--------------------------------------|-----------------|---------|--------------------------------------|
| `GITHUB_ACTIONS_RUNNER_HTTP_RETRY`   | `3` to `10`     | `3`     | Retry count on transient HTTP errors |
| `GITHUB_ACTIONS_RUNNER_HTTP_TIMEOUT` | `100` to `1200` | `100`   | Request timeout in seconds           |
