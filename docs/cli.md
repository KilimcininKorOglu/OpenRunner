# CLI Reference

OpenRunner provides seven subcommands: `configure`, `remove`, `run`, `update`, `reload`, `web-password`, and `mcp-token`. Option names are matched case-insensitively. For any argument repeated on the command line, the first value wins.

## Global Options

| Flag           | Description                         |
|----------------|-------------------------------------|
| `--help`, `/?` | Print command usage and exit        |
| `--version`    | Print the OpenRunner binary version |

## `openrunner configure`

Registers a repository, organization, or enterprise target into `<data_dir>/registrations/<name>` with file mode `0600`.

```sh
openrunner configure --unattended --url https://github.com/<org>/<repo> --token <token> --registration <name>
```

### `configure` Options

| Option                  | Type   | Description                                                                                                                        |
|-------------------------|--------|------------------------------------------------------------------------------------------------------------------------------------|
| `--unattended`          | Flag   | Disable interactive prompts; apply defaults for omitted options                                                                    |
| `--url <url>`           | String | Target repository, organization, or enterprise URL (required when `--unattended`)                                                  |
| `--token <token>`       | String | Registration token from GitHub (required with `--unattended` unless `--pat` is given)                                              |
| `--pat <token>`         | String | GitHub personal access token used instead of `--token` to request a registration token                                             |
| `--name <name>`         | String | Runner name visible in GitHub UI (defaults to hostname)                                                                            |
| `--runnergroup <group>` | String | Target runner group name (defaults to the default group)                                                                           |
| `--labels <L1,L2,...>`  | String | Comma-separated custom labels (required when `--no-default-labels` is used)                                                        |
| `--no-default-labels`   | Flag   | Omit default labels (`self-hosted`, `<os>`, `<arch>`, and `openrunner`)                                                            |
| `--work <dir>`          | String | Work folder name saved in the registration (default `_work`); it does not change where jobs run (`<data_dir>/work/<registration>`) |
| `--replace`             | Flag   | Replace any existing runner registered with the same name                                                                          |
| `--disableupdate`       | Flag   | Mark the registration to disable automatic runner updates                                                                          |
| `--ephemeral`           | Flag   | Configure the runner for one job and exit/unconfigure afterward                                                                    |
| `--registration <name>` | String | Registration directory name under `<data_dir>/registrations/` (defaults to runner name); it cannot start with `.`                  |

### Script Compatibility Options

The options below are accepted silently by `configure` so existing provisioning scripts written for the official runner continue to run without errors. They do not alter OpenRunner service installation:

- `--auth`
- `--generateServiceConfig`
- `--monitorsocketaddress`
- `--runasservice`
- `--username`
- `--windowslogonaccount`
- `--windowslogonpassword`

## `openrunner remove`

Unregisters a runner from GitHub (unless `--local` is passed) and deletes its local registration state.

```sh
openrunner remove --token <token> --registration <name>
```

### `remove` Options

| Option                  | Type   | Description                                                              |
|-------------------------|--------|--------------------------------------------------------------------------|
| `--token <token>`       | String | Removal token from GitHub                                                |
| `--pat <token>`         | String | Personal access token used to fetch a removal token                      |
| `--local`               | Flag   | Remove only the local registration files without calling GitHub          |
| `--registration <name>` | String | Registration directory name (optional when only one registration exists) |

## `openrunner run`

Starts the runner loop. When invoked without `--jitconfig`, OpenRunner loads all configured registrations under `<data_dir>/registrations/` and runs them concurrently in one process. It also serves a registration that `configure` adds later and lets go of one that is removed. Without any registration, the process stays up and waits for one. See [Adding and Removing Registrations](configuration.md#adding-and-removing-registrations).

```sh
openrunner run
```

### `run` Options

| Option                  | Type   | Description                                                                         |
|-------------------------|--------|-------------------------------------------------------------------------------------|
| `--jitconfig <base64>`  | String | Run a single ephemeral job from an encoded Just-In-Time (JIT) configuration payload |
| `--startuptype <value>` | String | Accepted for compatibility with official service scripts                            |

!!! note "`--once` is intentionally rejected"
    OpenRunner does not support `--once`. Use `configure --ephemeral` or `run --jitconfig` for single-job ephemeral runners.

## `openrunner update`

Checks for or installs a signed OpenRunner release into `<data_dir>/versions/<version>/openrunner` and atomically replaces `bin_link`, or the link `<data_dir>/versions/openrunner` when `bin_link` points to it. A running service then takes no new job, waits for its running jobs and restarts itself on the new version. See [Restarting the Service After Update](updating-and-troubleshooting.md#restarting-the-service-after-update).

```sh
openrunner update --check
openrunner update
openrunner update --version <version>
```

### `update` Options

| Option                | Type   | Description                                                                             |
|-----------------------|--------|-----------------------------------------------------------------------------------------|
| `--check`             | Flag   | Query release metadata and report whether a newer version exists without changing files |
| `--version <version>` | String | Download and install a specific version (for example `<version>`)                       |
| `--bin-link <path>`   | Path   | Override `bin_link` from config for this update invocation                              |
| `--force`             | Flag   | Install even when the target version matches or is older than the running binary        |

## `openrunner reload`

Makes the running service read its config file and its registrations again at once and prints the result. The command has no options.

```sh
sudo -u openrunner openrunner reload
```

The exit code is `0` when the reload succeeded. It is `1` when the config file has an error, when the registrations cannot be listed, or when no service answers. The command does not wait for a removed or replaced registration to finish its running job. The command reaches the service through the socket `<data_dir>/control.sock`, which only the service user and `root` can open.

You need this command only when you do not want to wait: the service also finds a changed config file and changed registrations by itself. See [Applying Changes to a Running Service](configuration.md#applying-changes-to-a-running-service).

## `openrunner web-password`

Asks twice for the password of the web interface and prints the `web_admin_password_hash` line for `config.toml`. The password needs at least 15 characters. The command has no options and changes no file.

```sh
sudo -u openrunner openrunner web-password
```

The questions go to standard error and the line goes to standard output. See [Turning On the Web Interface](web-interface.md#turning-on-the-web-interface).

## `openrunner mcp-token`

Makes a random token for MCP clients and prints the `mcp_token_hash` line for `config.toml`. The command has no options and changes no file.

```sh
sudo -u openrunner openrunner mcp-token
```

The token goes to standard error and the line goes to standard output. The token is shown only this one time, and the config file holds only its hash. See [Turning On the MCP Server](web-interface.md#turning-on-the-mcp-server).

## Environment Inputs (`ACTIONS_RUNNER_INPUT_*`)

OpenRunner reads `ACTIONS_RUNNER_INPUT_<NAME>` environment variables for `configure` and `run`, matching official runner provisioning scripts:

| Variable                            | Equivalent CLI Option |
|-------------------------------------|-----------------------|
| `ACTIONS_RUNNER_INPUT_URL`          | `--url`               |
| `ACTIONS_RUNNER_INPUT_TOKEN`        | `--token`             |
| `ACTIONS_RUNNER_INPUT_PAT`          | `--pat`               |
| `ACTIONS_RUNNER_INPUT_NAME`         | `--name`              |
| `ACTIONS_RUNNER_INPUT_RUNNERGROUP`  | `--runnergroup`       |
| `ACTIONS_RUNNER_INPUT_LABELS`       | `--labels`            |
| `ACTIONS_RUNNER_INPUT_WORK`         | `--work`              |
| `ACTIONS_RUNNER_INPUT_REPLACE`      | `--replace`           |
| `ACTIONS_RUNNER_INPUT_EPHEMERAL`    | `--ephemeral`         |
| `ACTIONS_RUNNER_INPUT_JITCONFIG`    | `--jitconfig`         |
| `ACTIONS_RUNNER_INPUT_REGISTRATION` | `--registration`      |

## Multi-Registration Workflow

Give each repository, organization, or enterprise registration a distinct `--registration` name:

```sh
sudo -u openrunner openrunner configure --unattended --url https://github.com/<org>/<repo-a> --token <token-a> --registration repo-a
sudo -u openrunner openrunner configure --unattended --url https://github.com/<org> --token <token-b> --registration org-b
```

A running service takes the new registrations within a few seconds, without a restart. On macOS `LaunchAgent` installs, prefix the commands with `OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml"`. Each registration stores its own credentials in `<data_dir>/registrations/<name>` and isolates its job workspaces in `<data_dir>/work/<name>`.
