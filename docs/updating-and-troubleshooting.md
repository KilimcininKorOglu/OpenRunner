# Updating and Troubleshooting

OpenRunner updates itself from signed GitHub Releases using an embedded public key and atomic symlink replacement.

## Updating OpenRunner

### Update Commands

```sh
openrunner update --check
openrunner update
openrunner update --version <version>
```

Available flags:

- `--check`: Queries `update_url` and prints the latest release tag without writing files.
- `--version <version>`: Installs a specific release tag instead of the latest release.
- `--bin-link <path>`: Overrides `bin_link` from `config.toml` for this run.
- `--force`: Permits reinstalling the same version or downgrading to an older version.

On macOS `LaunchAgent` installs, ensure `OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml"` is exported so `update` reads your user `data_dir` and `bin_link`.

An installation from a `.deb` or `.rpm` package or with Homebrew uses the same commands. They replace the binary and leave the package as it is, so the package manager keeps showing the version of the installed package. With Homebrew, `brew upgrade openrunner` also installs a new version.

On Windows, run the commands in PowerShell as an administrator. An update installs `<data_dir>\versions\<version>\openrunner.exe` and points the directory junction `<data_dir>\versions\current` to it. The new process has another process ID, because the Windows service starts it. The small process of the service itself changes to the new version at the next restart of the service. `--force` cannot replace the file of a version that runs.

### Signature and Binary Verification Chain

Before touching `bin_link`, `openrunner update` performs every check below:

1. Validates that `update_url` and all release asset URLs use `https://` and follows at most 5 redirects.
2. Enforces download caps (`1 MiB` metadata JSON, `64 KiB` `SHA256SUMS`, `8 KiB` `.minisig`, `64 MiB` binary).
3. Verifies `SHA256SUMS.minisig` against the embedded public key (`RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy`).
4. Verifies the target asset digest in `SHA256SUMS` and verifies `<asset>.minisig`.
5. Checks the executable header (ELF magic on Linux; 64-bit Mach-O magic on Apple Silicon macOS; `MZ` magic on Windows).
6. Refuses downgrades to an equal or older version unless `--force` is passed.
7. Installs the executable atomically into `<data_dir>/versions/<version>/openrunner` (`0755`) and atomically swaps the `bin_link` symlink. When `bin_link` points to `<data_dir>/versions/openrunner`, as the Linux install script sets it up, it swaps that symlink and leaves `bin_link` as it is.

### Updating from the Web Interface

While the [web interface or the MCP server](web-interface.md) is on, the service looks at `update_url` one minute after its start and then once a day. A newer version appears on the **Status** and **System** pages. **Install the update** on the **System** page then runs the same checks and the same installation as `openrunner update`. While `auto_update` is off, nothing is installed until you press the button or an MCP client uses the tool `install_update`.

The service runs as a normal user, so it can install a version only when `<data_dir>/versions` and the directory of the symlink it swaps are writable for it. The macOS install script sets it up that way. On Linux, a run of `deploy/install.sh` puts a symlink that the service can swap into `<data_dir>/versions`. An installation from before that link needs one run of the new script; until then, the page names the version and you install it with `openrunner update`.

### Automatic Updates

The service can install new versions without a request from you. This is off by default. To turn it on, set `auto_update` in `config.toml` or on the **Settings** page:

```toml
auto_update = true
```

The service then looks for a new version at once, one minute after each start, and once a day. It also does this while the web interface is off. It installs a new version as soon as it finds one, with the same checks as `openrunner update`, and restarts itself as the next section describes.

- **Time of the installation**: You cannot set an hour. From the installation until the restart, idle registrations take no new job. This lasts until the longest running job ends.
- **Web interface**: The restart ends every open session. You sign in again after it.
- **Failure**: The service writes the reason to its log, keeps the installed version, and tries again at the next look.
- **Requirements**: The service must be able to write the version, as [the section above](#updating-from-the-web-interface) describes, and it must have been started through `bin_link`. The install scripts set up both.
- **Older version**: Turn `auto_update` off before you install an older version with `--force`. The service installs the newest version again otherwise.

### Restarting the Service After Update

You do not restart the service after an update. A running service checks `bin_link` every 5 seconds. When another binary is installed there, by `openrunner update`, from the web interface, by `auto_update` or by a new run of the install script, the service does these steps:

1. It takes no new job. GitHub shows the idle registrations as offline.
2. It waits until the running jobs end. There is no time limit, and you can still cancel a job on GitHub.
3. It restarts itself on the new version with the same process ID. All registrations come online again.

Idle registrations stay offline until the longest running job ends. If you stop the service during the wait, it stops the running jobs and does not restart itself.

The automatic restart works only when the service was started through `bin_link`, as the installed `systemd` unit and `LaunchAgent` do. The service log shows `A new version is installed.` when the wait starts. If this line does not appear within 10 seconds after the update, the running version does not have the automatic restart. Restart the service once when no job runs:

=== "Linux (`systemd`)"

    ```sh
    sudo systemctl restart openrunner
    ```

=== "macOS (`LaunchAgent`)"

    ```sh
    launchctl kickstart -k "gui/$(id -u)/com.openrunner.agent"
    ```

=== "Windows"

    ```powershell
    Restart-Service openrunner
    ```

## Troubleshooting

Start with [`openrunner doctor`](cli.md#openrunner-doctor). It checks the settings, Docker, SELinux, the connection to GitHub, and each registration, and it names the reason of every problem it finds:

```sh
sudo -u openrunner openrunner doctor
```

### `Container operations are disabled in host execution mode` or `Container operations are only supported on Linux runners`

- **Cause**: A job declared `container:` or `services:`, or used a Docker action while `execution_mode = "host"` is active, or the registration runs on Windows, which refuses containers in every mode.
- **Fix**: Set `execution_mode = "auto"` or `"container"` on Linux (globally or under `[registrations.<name>]`) if Docker is installed, or target a Linux runner label (`[self-hosted, Linux, openrunner]`) for container workloads.

### Docker permission errors (`permission denied` on Docker socket)

- **Cause**: On Linux, the `openrunner` user is not in the `docker` group or the Docker daemon was installed after `deploy/install.sh`.
- **Fix**: Add the user and restart both groups/services:
  ```sh
  sudo usermod -aG docker openrunner
  sudo systemctl restart openrunner
  ```

### SELinux denies executing the binary from `systemd`

- **Cause**: On SELinux-enforcing hosts, `<data_dir>/versions` lacks the `bin_t` label (for example after moving `data_dir` to a custom directory).
- **Fix**: Apply persistent `bin_t` labeling:
  ```sh
  sudo semanage fcontext -a -t bin_t '/var/lib/openrunner/versions(/.*)?'
  sudo restorecon -RF /var/lib/openrunner/versions
  ```

### `running scripts is disabled on this system` on Windows

- **Cause**: Windows 10 and 11 run no PowerShell script by default. `install.ps1` allows them for the service, but a policy of your organization comes first. A service without this setting was not installed with `install.ps1`.
- **Fix**: Run `install.ps1` with `-Apply` again and restart the service when no job runs. If a policy forbids scripts, ask its administrator, or use `shell: cmd` or `shell: bash` in the steps.

### Registration fails with existing name

- **Cause**: A runner with the same name already exists in GitHub for that target.
- **Fix**: Pass `--replace` to `openrunner configure`, or specify a unique `--name <runner-name>` and `--registration <dir-name>`.

### Proxy is ignored for `ALL_PROXY`

- **Cause**: OpenRunner reads `https_proxy`/`HTTPS_PROXY`, `http_proxy`/`HTTP_PROXY`, and `no_proxy`/`NO_PROXY`, and intentionally ignores `ALL_PROXY`.
- **Fix**: Export `https_proxy` and `http_proxy` (plus `no_proxy` if needed) in the service environment.

### `LaunchAgent` ignores manual `config.toml` edits

- **Cause**: `openrunner` was run interactively without `OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml"`, so the CLI fell back to `/etc/openrunner/config.toml` defaults instead of the user `LaunchAgent` config.
- **Fix**: Always pass `OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml"` when running `configure`, `remove`, `update`, `reload`, `list`, `status`, `doctor`, `settings`, or `set` for a macOS `LaunchAgent` install. The `openrunner` command that Homebrew installs does this itself.

### `Fork pull request jobs are disabled for this registration.`

- **Cause**: The registration name is listed in `fork_pull_requests_disabled` (`OPENRUNNER_FORK_PULL_REQUESTS_DISABLED`) and a pull request originated from a fork.
- **Fix**: This protection is working as configured. Only remove the registration from `fork_pull_requests_disabled` if you trust external fork workflows on that runner.
