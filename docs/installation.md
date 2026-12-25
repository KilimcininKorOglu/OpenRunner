# Installation

OpenRunner ships prebuilt release binaries for Linux, Apple Silicon macOS, and Windows, deployment scripts for `systemd`, `LaunchAgent`, and the Windows service, and reproducible build targets for compiling from source.

## Release Artifacts

Each GitHub Release publishes:

| File                                                                      | Target                  | Notes                                                               |
|---------------------------------------------------------------------------|-------------------------|---------------------------------------------------------------------|
| `openrunner-linux-x64`                                                    | Linux `x86_64`          | Static `musl` ELF binary                                            |
| `openrunner-linux-arm64`                                                  | Linux `aarch64`         | Static `musl` ELF binary                                            |
| `openrunner-darwin-arm64`                                                 | macOS `arm64`           | Apple Silicon 64-bit Mach-O binary                                  |
| `openrunner_<version>_amd64.deb`, `openrunner_<version>_arm64.deb`        | Debian, Ubuntu          | Package with the binary, the install script, and the `systemd` unit |
| `openrunner-<version>-1.x86_64.rpm`, `openrunner-<version>-1.aarch64.rpm` | RHEL, AlmaLinux, Fedora | The same content as an RPM package                                  |
| `openrunner-darwin-arm64.tar.gz`                                          | macOS `arm64`           | The files that the [Homebrew](#homebrew) cask installs              |
| `openrunner-windows-x64.exe`                                              | Windows `x64`           | Static 64-bit PE binary                                             |
| `openrunner-windows-arm64.exe`                                            | Windows `arm64`         | Static 64-bit PE binary                                             |
| `install.ps1`                                                             | Windows                 | The [install script](#windows)                                      |
| `<file>.minisig`                                                          | Signature               | Minisign signature for each binary and package                      |
| `SHA256SUMS`                                                              | Checksums               | SHA-256 digests for all published binaries and packages             |
| `SHA256SUMS.minisig`                                                      | Signature               | Minisign signature for `SHA256SUMS`                                 |

### Verifying Downloads

Always verify both `SHA256SUMS` and the target binary signature against the embedded OpenRunner release public key (`RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy`):

```sh
minisign -Vm SHA256SUMS -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
sha256sum -c SHA256SUMS --ignore-missing
minisign -Vm openrunner-linux-x64 -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
```

On macOS, replace `sha256sum` with `shasum -a 256` and replace `openrunner-linux-x64` with `openrunner-darwin-arm64`. To verify a package, use its file name in place of the binary.

On Windows, `minisign` works the same way. Compare the output of `Get-FileHash` with the line of the file in `SHA256SUMS`:

```powershell
minisign -Vm SHA256SUMS -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
minisign -Vm openrunner-windows-x64.exe -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
minisign -Vm install.ps1 -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
Get-FileHash openrunner-windows-x64.exe, install.ps1
```

## Linux Packages (`.deb` and `.rpm`)

A package needs no other file. Download the one for your distribution and architecture, verify it, and install it:

```sh
sudo apt install ./openrunner_<version>_amd64.deb
sudo dnf install ./openrunner-<version>-1.x86_64.rpm
```

The package sets up the same user, directories, symlinks, and SELinux labels as [`deploy/install.sh`](#what-deployinstallsh-does). It then starts the service and enables it at boot. The service waits until you add the first registration:

```sh
sudo -u openrunner openrunner configure --unattended --url https://github.com/<org>/<repo> --token <token> --registration <name>
```

The packages have no `apt` or `dnf` repository and no GPG signature. The `minisign` signature proves their origin.

- **Updates**: `openrunner update`, the web interface, and `auto_update` work as in every other installation. They replace the binary and not the package, so `dpkg -l` and `rpm -q` keep showing the version of the package you installed.
- **Installing a newer package**: The running service lets its jobs end and then restarts itself on the new version. A service that you stopped stays stopped. A package never replaces a newer installed version.
- **Existing `deploy/install.sh` installation**: You can install the package over it. Registrations and settings stay. The package removes `/etc/systemd/system/openrunner.service` when it is the same as its own unit, and keeps a unit that you changed.
- **Docker**: Install Docker first, so that the `openrunner` user gets into the `docker` group. If you install it later, see [Troubleshooting](updating-and-troubleshooting.md).
- **`sudo` for host jobs**: The package holds the install script. This command turns on the option that [Host Jobs with `sudo`](#host-jobs-with-sudo) describes:

  ```sh
  sudo /usr/lib/openrunner/install.sh --binary /usr/local/bin/openrunner --version "$(sudo openrunner --version)" --unit-dir /usr/lib/systemd/system --host-sudo --apply
  sudo systemctl restart openrunner
  ```

### Removing a Package

The removal stops the service and its running jobs:

```sh
sudo apt remove openrunner
sudo dnf remove openrunner
```

Registrations, keys, settings, caches, and the job history stay in `/var/lib/openrunner` and `/etc/openrunner`, and a later installation uses them again. To delete them too, run `sudo apt purge openrunner`. An RPM package has no purge, so delete them by hand:

```sh
sudo rm -r /var/lib/openrunner /etc/openrunner
```

If you turned on `--host-sudo`, `dnf remove` also leaves its two files. The `rm` command in [Host Jobs with `sudo`](#host-jobs-with-sudo) deletes them.

Remove the registrations from GitHub first, with `openrunner remove` or on the **Runners** page. Otherwise GitHub lists them as offline.

## Linux (`systemd`)

Use `deploy/install.sh` to install the binary, directories, configuration file, and `systemd` unit. The script defaults to dry-run mode and only writes files when `--apply` is passed.

```sh
sudo deploy/install.sh --binary ./openrunner-linux-x64 --version <version> --apply
```

### `deploy/install.sh` Options

| Option              | Default                     | Purpose                                                                                                                            |
|---------------------|-----------------------------|------------------------------------------------------------------------------------------------------------------------------------|
| `--apply`           | Off (dry-run)               | Apply filesystem, user, SELinux, and `systemd` changes                                                                             |
| `--binary PATH`     | Required                    | Path to the compiled executable `openrunner` binary                                                                                |
| `--version VERSION` | Script default              | Subdirectory name under `<data_dir>/versions/` (`A-Za-z0-9._-`)                                                                    |
| `--config-dir DIR`  | `/etc/openrunner`           | Directory holding `config.toml` (`0750`, config written with `0600`)                                                               |
| `--data-dir DIR`    | `/var/lib/openrunner`       | Directory for `versions/`, `registrations/`, `work/`, `cache/`, `externals/`, and `pages/`                                         |
| `--bin-link PATH`   | `/usr/local/bin/openrunner` | Symlink to `<data_dir>/versions/openrunner`, which points to the installed version                                                 |
| `--unit-dir DIR`    | `/etc/systemd/system`       | Target directory for `openrunner.service`                                                                                          |
| `--no-user`         | Off                         | Skip creating the `openrunner` user or running `chown`                                                                             |
| `--no-systemd`      | Off                         | Skip copying `openrunner.service` and running `systemctl daemon-reload`                                                            |
| `--host-sudo`       | Off                         | Let host jobs run `sudo`: install the sudoers rule and the unit drop-in described in [Host Jobs with `sudo`](#host-jobs-with-sudo) |
| `--sudoers-dir DIR` | `/etc/sudoers.d`            | Directory for the sudoers rule that `--host-sudo` writes                                                                           |

### What `deploy/install.sh` Does

1. With `--apply --host-sudo`, checks before any write that `visudo` is on `PATH`, that `--sudoers-dir` exists, and that `visudo -cf -` accepts the rule. If one check fails, the script stops and writes nothing.
2. Creates the system user and group `openrunner` (home directory `<data_dir>`, shell `/usr/sbin/nologin`) unless `--no-user` is passed.
3. If the `docker` group exists on the host, adds `openrunner` to `docker`. Docker is optional; hosts without Docker can still run native jobs under `auto` or `host` mode.
4. Creates `<config_dir>`, `<data_dir>`, `<data_dir>/versions`, and `<data_dir>/versions/<version>` with mode `0750`.
5. Atomically installs the binary at `<data_dir>/versions/<version>/openrunner` (`0755`) and writes a starter `<config_dir>/config.toml` (`0600`) if one does not already exist.
6. On SELinux-enforcing systems (`selinuxenabled` succeeds), labels `<data_dir>/versions` as `bin_t` so `systemd` can execute versioned binaries. When running as `root` with `semanage` and `restorecon` available (`policycoreutils-python-utils`), it installs a persistent file context rule and runs `restorecon -RF`; otherwise it falls back to `chcon -R -t bin_t`.
7. Atomically links `<data_dir>/versions/openrunner` to the installed binary, and `--bin-link` to that link. The service can replace the first link, so it can install an update from its web interface. An installation where `--bin-link` points straight to a version changes to this layout.
8. With `--host-sudo`, atomically writes the sudoers rule `<sudoers_dir>/openrunner` (`0440`).
9. Installs `deploy/openrunner.service` into `--unit-dir` and reloads `systemd` unless `--no-systemd` is passed. With `--host-sudo`, it writes the drop-in `<unit_dir>/openrunner.service.d/host-sudo.conf` (`0644`) before the reload.

### Configuring and Enabling on Linux

Register one or more targets as the `openrunner` user, then enable and start the unit:

```sh
sudo -u openrunner openrunner configure --unattended --url https://github.com/<org>/<repo> --token <token> --registration <name>
sudo systemctl enable --now openrunner
```

The unit runs `ExecStart=/usr/local/bin/openrunner run` as `openrunner:openrunner` with `ProtectSystem=strict`, `ProtectHome=true`, `ReadWritePaths=/var/lib/openrunner -/etc/openrunner`, `NoNewPrivileges=true`, and `PrivateTmp=true`. If you change `--config-dir`, `--data-dir`, or `--bin-link` to custom paths, adjust the installed `openrunner.service` accordingly.

A running service gets a changed unit only after `systemctl restart openrunner`; the restart after an update is not enough. The script tells you when a later run changed the unit. `systemctl restart` stops the running jobs, so run it when no job runs.

### Host Jobs with `sudo`

Host jobs run as the `openrunner` user inside the unit sandbox. With the shipped unit, `sudo` fails with `The "no new privileges" flag is set`, and system paths such as `/usr` are read-only even for `root`. Steps that install packages on the host therefore fail. Container jobs are not affected, because Docker starts their containers outside the unit.

To let host jobs run `sudo`, add `--host-sudo` to the install command:

```sh
sudo deploy/install.sh --binary ./openrunner-linux-x64 --version <version> --host-sudo --apply
sudo systemctl restart openrunner
```

The option writes two files:

- `<sudoers_dir>/openrunner` (`0440`) with the rule `openrunner ALL=(ALL) NOPASSWD: ALL`.
- `<unit_dir>/openrunner.service.d/host-sudo.conf` (`0644`), which sets `NoNewPrivileges`, `ProtectSystem`, `ProtectHome`, `ProtectKernelTunables`, `LockPersonality`, and `RestrictRealtime` to `false`. With `User=` set, each of the last three settings also sets the "no new privileges" flag, so `sudo` fails while one of them is on. `PrivateTmp` and `ProtectControlGroups` stay on.

A running service gets the drop-in only after `systemctl restart openrunner`. Every job of a host-mode registration can then run any command as `root`, so use the option only for registrations that run trusted workflows.

A later `deploy/install.sh` run without `--host-sudo`, such as a version upgrade, keeps both files. `openrunner update` changes only the binary and the symlink to it. To remove the option, also from an installation with a package:

```sh
sudo rm -f /etc/sudoers.d/openrunner {/etc,/usr/lib}/systemd/system/openrunner.service.d/host-sudo.conf
sudo systemctl daemon-reload
sudo systemctl restart openrunner
```

## macOS (Apple Silicon, `LaunchAgent`)

There are two ways to install OpenRunner on a Mac: Homebrew, or the install script. Both use the same directories.

### Homebrew

One command installs OpenRunner and starts the service:

```sh
brew install --cask KilimcininKorOglu/tap/openrunner
```

The service also starts at each login. It waits until you add the first registration:

```sh
openrunner configure --unattended --url https://github.com/<org>/<repo> --token <token> --registration <name>
```

The `openrunner` command of Homebrew uses `$HOME/.config/openrunner/config.toml` when `OPENRUNNER_CONFIG` is not set.

- **Updates**: `brew upgrade openrunner`, `openrunner update`, the web interface, and `auto_update` all install a new version. The running service lets its jobs end and then restarts itself. A service that you stopped stays stopped.
- **Version that Homebrew shows**: `openrunner update`, the web interface, and `auto_update` replace the binary and not the cask, so `brew list --versions` shows the old version until the next `brew upgrade`. Homebrew never replaces a newer installed version.
- **Existing `deploy/install-macos.sh` installation**: You can install the cask over it. Registrations and settings stay. The cask refuses an installation that uses other directories.
- **Quarantine**: The binary has no Apple Developer signature. The cask removes the quarantine mark from its files, because macOS would otherwise hold the service back. Homebrew checks the SHA-256 of the download first.

The removal stops the service and its running jobs:

```sh
brew uninstall openrunner
```

Registrations, keys, settings, caches, and the job history stay in `$HOME/.local/share/openrunner` and `$HOME/.config/openrunner`, and a later installation uses them again. To move them and the logs to the Trash too, run `brew uninstall --zap openrunner`. Remove the registrations from GitHub first, with `openrunner remove` or on the **Runners** page. Otherwise GitHub lists them as offline.

### Install Script

Use `deploy/install-macos.sh` to install OpenRunner as a per-user `LaunchAgent`. The script runs in dry-run mode unless `--apply` is passed.

```sh
deploy/install-macos.sh --binary ./openrunner-darwin-arm64 --version <version> --apply
```

### `deploy/install-macos.sh` Options

| Option              | Default                         | Purpose                                                              |
|---------------------|---------------------------------|----------------------------------------------------------------------|
| `--apply`           | Off (dry-run)                   | Write binary, config, symlink, plist, and load agent via `launchctl` |
| `--binary PATH`     | Required                        | Path to the Apple Silicon `openrunner` binary                        |
| `--version VERSION` | Script default                  | Subdirectory name under `<data_dir>/versions/`                       |
| `--config-dir DIR`  | `$HOME/.config/openrunner`      | Directory holding `config.toml` (`0600`)                             |
| `--data-dir DIR`    | `$HOME/.local/share/openrunner` | Runner data directory                                                |
| `--bin-link PATH`   | `$HOME/.local/bin/openrunner`   | Symlink target updated by `openrunner update`                        |
| `--agent-dir DIR`   | `$HOME/Library/LaunchAgents`    | Destination directory for `<label>.plist`                            |
| `--log-dir DIR`     | `$HOME/Library/Logs/openrunner` | Directory for `openrunner.out.log` and `openrunner.err.log`          |
| `--label LABEL`     | `com.openrunner.agent`          | `LaunchAgent` label                                                  |
| `--no-launchctl`    | Off                             | Skip `launchctl bootout` and `launchctl bootstrap`                   |

### Configuring and Managing on macOS

Because `deploy/install-macos.sh` sets `data_dir` and `bin_link` inside `$HOME/.config/openrunner/config.toml` and passes `OPENRUNNER_CONFIG` to the `LaunchAgent`, pass the same config path when running CLI commands manually:

```sh
OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml" "$HOME/.local/bin/openrunner" configure \
  --unattended \
  --url https://github.com/<org>/<repo> \
  --token <token> \
  --registration <name>
```

The running agent takes the new registration within a few seconds, without a restart.

Useful `LaunchAgent` commands:

- Restart the agent: `launchctl kickstart -k "gui/$(id -u)/com.openrunner.agent"`
- Unload agent: `launchctl bootout "gui/$(id -u)/com.openrunner.agent"`
- View logs: `tail -f "$HOME/Library/Logs/openrunner/openrunner.out.log" "$HOME/Library/Logs/openrunner/openrunner.err.log"`

## Windows

OpenRunner runs on Windows `x64` and `arm64` as a Windows service. Download the binary for your architecture and `install.ps1` from the release, and [verify both](#verifying-downloads). Then open PowerShell as an administrator:

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -Binary .\openrunner-windows-x64.exe -Version <version>
powershell -ExecutionPolicy Bypass -File .\install.ps1 -Binary .\openrunner-windows-x64.exe -Version <version> -Apply
```

The first command only prints what it would do. The second one installs OpenRunner and starts the service. The service waits until you add the first registration. Open a new PowerShell window as an administrator, so that it knows the `openrunner` command:

```powershell
openrunner configure --unattended --url https://github.com/<org>/<repo> --token <token> --registration <name>
```

Run every `openrunner` command as an administrator, because other users cannot read the files of the service.

### `install.ps1` Options

| Option               | Default                       | Purpose                                                                         |
|----------------------|-------------------------------|---------------------------------------------------------------------------------|
| `-Apply`             | Off (dry-run)                 | Apply the changes to the system                                                 |
| `-Binary PATH`       | Required                      | Path to the `openrunner` binary                                                 |
| `-Version VERSION`   | Script default                | Subdirectory name under `<data_dir>\versions\`                                  |
| `-ConfigDir DIR`     | `C:\ProgramData\openrunner`   | Directory of `config.toml` and of the service log                               |
| `-DataDir DIR`       | `C:\ProgramData\openrunner`   | Data directory                                                                  |
| `-BinDir DIR`        | `C:\Program Files\OpenRunner` | Directory of the `openrunner` command. The script adds it to `PATH`             |
| `-Account NAME`      | `NT AUTHORITY\NetworkService` | Account that runs the service and the jobs. A later run keeps the installed one |
| `-Password PASSWORD` | Asked when needed             | Password of the account, as a PowerShell `SecureString`                         |
| `-NoService`         | Off                           | Leave out the service, its event log source, and `PATH`                         |

### What `install.ps1` Does

1. Refuses a data or config directory that contains files of another account.
2. Gives access to the data and config directories only to the service account, `SYSTEM`, and the administrators. All files below them inherit this access.
3. Installs the binary at `<data_dir>\versions\<version>\openrunner.exe` and points the directory junction `<data_dir>\versions\current` to it.
4. Links `C:\Program Files\OpenRunner\openrunner.exe` to that binary and adds the directory to `PATH`. Only administrators can write there.
5. Writes a starter `config.toml` if there is none.
6. Installs the service `openrunner` with a delayed automatic start. Windows starts the service again after a failure.
7. Sets `PSExecutionPolicyPreference=RemoteSigned` for the service. Windows 10 and 11 run no PowerShell script by default, so every `run` step without a `shell` would fail otherwise. The setting does not change PowerShell outside the jobs.

### Account of the Service

Jobs run with the rights of the service account. `NT AUTHORITY\NetworkService` has few rights and no password. It cannot write to `C:\Program Files` and does not see tools that are installed only for your user, for example a Rust toolchain below your profile. To use another account, wait until no job runs, because the script takes the rights of the old account away at once. Then run the script again and restart the service:

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -Binary .\openrunner-windows-x64.exe -Version <version> -Account .\<user> -Apply
Restart-Service openrunner
```

### Tools for Jobs on Windows

- **Git**: Install Git for Windows in its default directory. `actions/checkout` uses it. `actions/cache` needs the `gzip` program of Git to save a cache. OpenRunner puts `C:\Program Files\Git\usr\bin` at the end of the `PATH` of each job, so you do not have to set it. The `PATH` of the computer does not change.
- **`actions/setup-dotnet`**: The action installs .NET below `C:\Program Files` by default, and the default service account cannot write there. Set `DOTNET_INSTALL_DIR` for the step, for example to `${{ runner.temp }}\dotnet`.
- **Letters outside ASCII in a script**: Windows PowerShell 5.1 reads a script without a byte order mark in the code page of the system. Pass such text through `env`, or install PowerShell 7. Steps without a `shell` then use PowerShell 7.
- **Containers**: `container:`, `services:`, and Docker actions do not run on Windows. See [Execution Modes](execution-modes.md).

### Managing the Service

```powershell
Restart-Service openrunner
Stop-Service openrunner
Get-Content C:\ProgramData\openrunner\logs\openrunner.log -Encoding UTF8 -Tail 50 -Wait
```

`Restart-Service` and `Stop-Service` stop the running jobs. When the service cannot start, the reason is also in the **Application** event log under the source `OpenRunner`.

### Removing OpenRunner from Windows

Remove the registrations from GitHub first, with `openrunner remove` or on the **Runners** page. Then run in PowerShell as an administrator:

```powershell
Stop-Service openrunner
sc.exe delete openrunner
Remove-Item HKLM:\SYSTEM\CurrentControlSet\Services\EventLog\Application\OpenRunner
cmd /c rmdir /s /q "C:\Program Files\OpenRunner"
```

Registrations, keys, settings, caches, and the job history stay in `C:\ProgramData\openrunner`, and a later installation uses them again. To delete them too, run `cmd /c rmdir /s /q C:\ProgramData\openrunner`. Then remove `C:\Program Files\OpenRunner` from `PATH` in the environment variables of the system.

## Building from Source

OpenRunner pins its Rust toolchain in `rust-toolchain.toml` and builds a static ICU4C library (`crates/openrunner-icu`) during compilation.

### Host Build and Test Suite

```sh
make build
make check
```

`make check` runs formatting (`cargo fmt --all --check`), Clippy (`-D warnings`), all workspace tests, the web interface script tests (`node --test`, Node.js 22.7 or later), cyclomatic complexity checks (`lizard -C 10`), and capture tool checks (`ruff`, Python `unittest`, `pyright`).

### Static Linux Release Binaries (`x64` and `arm64`)

```sh
make musl
```

`make musl` requires `cargo-zigbuild` and the pinned `zig` version specified by `zig_pin` in `tools/icu/build.sh` (`uv tool install ziglang==<zig_pin>`, or point `ZIG_PYTHON` to a Python environment with that package). Always use the pinned Zig version, because newer Zig allocators for musl retain freed heap pages and cause RSS growth across jobs.

### Linux Packages

```sh
make packages
```

`make packages` puts the binaries of `make musl` into `.deb` and `.rpm` files below `target/packages`. It then installs, reinstalls, and removes the packages for your architecture in Ubuntu and AlmaLinux containers, so it needs Docker. It downloads `nfpm` in a pinned version and checks its SHA-256.

### Apple Silicon macOS Release Binary

Run directly on Apple Silicon macOS:

```sh
tools/icu/build.sh aarch64-apple-darwin
cargo build --release --target aarch64-apple-darwin
```
