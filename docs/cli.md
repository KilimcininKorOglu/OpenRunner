# CLI Reference

OpenRunner provides thirteen subcommands: `configure`, `remove`, `run`, `update`, `reload`, `list`, `status`, `doctor`, `settings`, `set`, `web-password`, `mcp-token`, and `app connect`. Option names are matched case-insensitively. For any argument repeated on the command line, the first value wins.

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

!!! note "`openrunner service` on Windows"
    The Windows service that `install.ps1` installs starts OpenRunner with this command. It works only when Windows starts it as a service. Use `openrunner run` in a terminal.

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

## `openrunner list`

Lists the registrations under `<data_dir>/registrations/`: the name, the address on GitHub, and the execution mode (`auto`, `host`, or `container`) of each one. The command has no options, works while the service is stopped, and does not open the credential files.

```sh
sudo -u openrunner openrunner list
```

A registration that cannot be read keeps its line, which then shows the reason. The exit code is `1` in that case and `0` otherwise.

## `openrunner status`

Asks the running service what it does. The answer shows the version, the start time, and for each registration whether it is connected and whether it runs a job. The command has no options and also works while the web interface is off.

```sh
sudo -u openrunner openrunner status
```

While a [limit for new jobs](configuration.md#limiting-the-jobs-of-the-server) is reached, the answer names the reason and shows each idle registration as `waiting`. The answer also tells when the service waits for its running jobs before a restart. It names a newer version only while the [web interface or the MCP server](web-interface.md) or [`auto_update`](updating-and-troubleshooting.md#automatic-updates) is on, because the service looks for one only then.

The exit code is `0` when the service answered and `1` when no service answers, so a monitoring script can use the command. Like `reload`, it uses the socket `<data_dir>/control.sock`, which only the service user and `root` can open.

## `openrunner doctor`

Looks for what keeps this machine from running jobs. The command has no options and changes nothing. Run it as the service user, because the checks depend on the permissions of that user:

```sh
sudo -u openrunner openrunner doctor
```

Each check writes one line that starts with `ok`, `warning`, `error`, or `skipped` and names the reason. The exit code is `1` when at least one line is an `error`, and `0` otherwise.

| Check            | What it looks at                                                                                                                                                                                                                           |
|------------------|--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `config file`    | The settings are valid and a service could start with them. When they cannot be read, the other checks are skipped.                                                                                                                        |
| `data directory` | The user can list and create files in `data_dir`.                                                                                                                                                                                          |
| `service`        | A running service answers. A stopped service is a `warning`.                                                                                                                                                                               |
| `docker`         | The Docker engine answers and is new enough. A failure is an `error` when a registration uses the `container` mode and a `warning` in the `auto` mode. The check is skipped in the `host` mode, on macOS, and on Windows.                  |
| `selinux`        | The binary behind `bin_link` has the type `bin_t`. The check is skipped where SELinux does not enforce.                                                                                                                                    |
| `connection`     | GitHub answers at each address that jobs need. An answer that does not come from GitHub, for example from a proxy, is an `error`.                                                                                                          |
| `registration`   | GitHub accepts the credentials of each registration. The command asks for an access token, does not show it, and drops it. A registration that was deleted on GitHub is an `error`; the rest of an interrupted `configure` is a `warning`. |

The requests use the proxy variables and the certificates of the environment in which you start the command. If only the service has a proxy, set the same variables for the command.

## `openrunner settings`

Lists the settings of the config file: the name, the value, and when a change of it is used. A setting that an environment variable sets shows the name of the variable instead. The values of the single registrations follow. The command has no options and works while the service is stopped.

```sh
sudo -u openrunner openrunner settings
```

The list has the settings that you can change on the **Settings** page of the [web interface](web-interface.md). It does not show the login of the web interface or the hash of the MCP token.

## `openrunner set`

Changes one setting in the config file. A running service uses the change at once, or after a restart when the setting needs one. The name is one that `openrunner settings` lists.

```sh
sudo -u openrunner openrunner set max_concurrent_jobs 2
sudo -u openrunner openrunner set min_free_disk 10GB
sudo -u openrunner openrunner set fork_pull_requests_disabled repo-a,repo-b
sudo -u openrunner openrunner set execution_mode container --registration repo-a
```

| Option                  | Type   | Description                                                                                                                                |
|-------------------------|--------|--------------------------------------------------------------------------------------------------------------------------------------------|
| `--registration <name>` | String | Change `cpus`, `memory`, `execution_mode`, `cache_server`, or `extra_env` only for this registration; the value `""` removes the own value |

`extra_env` takes all [environment variables of the registration](configuration.md#environment-variables-for-the-jobs-of-one-registration) at once, one `NAME=value` on each line. A variable that the new value does not name is removed:

```sh
sudo -u openrunner openrunner set extra_env $'LANG=C.UTF-8\nJAVA_HOME=/opt/jdk' --registration repo-a
```

The command keeps the comments and the other lines of the file. It refuses a wrong value, a setting that an environment variable sets, and a change with which the service could not start. The file then stays as it is, and the exit code is `1`. The exit code is also `1` when a running service did not take the change.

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

## `openrunner app connect`

Connects this server with a GitHub App of its own in your GitHub account. The command has no options.

```sh
sudo -u openrunner openrunner app connect
```

The command prints an address of this server (`http://127.0.0.1:<port>/...`) and waits. Open the address in a browser on the server. From another computer, first open the SSH tunnel that the command prints (`ssh -L <port>:127.0.0.1:<port> SERVER`, with your SSH name for the server) and keep it open. Then open the same address in the browser of that computer.

The page sends the request of the server to GitHub, and you confirm the App there. GitHub sends the browser back to the same address of the server, so the code of the App reaches no other site. The command then gets the App and its key from GitHub, keeps them in `<data_dir>/github-app.json` (mode `0600`), prints the address where you choose the repositories of the App, and ends.

The address is good for one hour and for one use, and the command ends without an App after that hour. A server keeps one App, so the command refuses a server that has one. The exit code is `1` when the server got no App. GitHub registers the App before the command gets it: when the command fails after you confirmed, delete the new App on GitHub (Settings, Developer settings, GitHub Apps) before you start again.

The Registrations page of the web interface connects the App with one button, without this command. [Registrations Through a GitHub App](github-app.md) tells what the server does with the App.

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

A running service takes the new registrations within a few seconds, without a restart. On macOS `LaunchAgent` installs, prefix the commands with `OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml"`. On Windows, run every command in this guide as an administrator and leave out `sudo -u openrunner`. Each registration stores its own credentials in `<data_dir>/registrations/<name>` and isolates its job workspaces in `<data_dir>/work/<name>`.
