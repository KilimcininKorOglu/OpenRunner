# Quick Start

This guide gets an OpenRunner instance installed, registered, and executing jobs in minutes on Linux (`x64` or `arm64`), Apple Silicon macOS (`arm64`), or Windows (`x64` or `arm64`).

## Prerequisites

- A `github.com` repository, organization, or enterprise where you can create a runner registration token.
- `minisign` installed to verify release signatures before running the downloaded binary.
- Optional: Docker if your workflows use `container:`, `services:`, or Docker/Dockerfile actions. Plain jobs run directly on the host without Docker under the default `auto` execution mode.

!!! tip "Debian, Ubuntu, RHEL, AlmaLinux, and Fedora"
    Each release also has `.deb` and `.rpm` packages. One command installs OpenRunner and starts the service, and you continue with [step 3](#3-add-a-registration). See [Linux Packages](installation.md#linux-packages-deb-and-rpm).

!!! tip "macOS with Homebrew"
    `brew install --cask KilimcininKorOglu/tap/openrunner` installs OpenRunner and starts the service, and you continue with [step 3](#3-add-a-registration). See [Homebrew](installation.md#homebrew).

!!! tip "Windows"
    `install.ps1` from the release installs OpenRunner and starts the service, and you continue with [step 3](#3-add-a-registration). See [Windows](installation.md#windows).

## 1. Download and Verify the Release Binary

Download the binary matching your host architecture (`openrunner-linux-x64`, `openrunner-linux-arm64`, or `openrunner-darwin-arm64`), its `.minisig` signature file, `SHA256SUMS`, and `SHA256SUMS.minisig` from the repository Releases page.

Verify the checksums and binary signature with the embedded OpenRunner public key:

=== "Linux (`x64` / `arm64`)"

    ```sh
    minisign -Vm SHA256SUMS -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
    sha256sum -c SHA256SUMS --ignore-missing
    minisign -Vm openrunner-linux-x64 -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
    chmod +x openrunner-linux-x64
    ```

=== "macOS (Apple Silicon)"

    ```sh
    minisign -Vm SHA256SUMS -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
    shasum -a 256 -c SHA256SUMS --ignore-missing
    minisign -Vm openrunner-darwin-arm64 -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
    chmod +x openrunner-darwin-arm64
    ```

Replace `openrunner-linux-x64` with `openrunner-linux-arm64` on Linux ARM64 hosts.

## 2. Install the System Files and Service

Both deploy scripts run in dry-run mode by default so you can inspect every action before writing to disk. Pass `--apply` when ready.

=== "Linux (`systemd`)"

    ```sh
    sudo deploy/install.sh --binary ./openrunner-linux-x64 --version <version>
    sudo deploy/install.sh --binary ./openrunner-linux-x64 --version <version> --apply
    ```

    This creates the `openrunner` user (adding it to the `docker` group if present), creates `/etc/openrunner/config.toml` (`0600`), installs `/var/lib/openrunner/versions/<version>/openrunner`, links `/usr/local/bin/openrunner`, applies SELinux `bin_t` labels if enforcing, and installs `openrunner.service`.

=== "macOS (`LaunchAgent`)"

    ```sh
    deploy/install-macos.sh --binary ./openrunner-darwin-arm64 --version <version>
    deploy/install-macos.sh --binary ./openrunner-darwin-arm64 --version <version> --apply
    ```

    This installs `$HOME/.local/share/openrunner/versions/<version>/openrunner`, writes `$HOME/.config/openrunner/config.toml` (`0600`), links `$HOME/.local/bin/openrunner`, and installs and loads `com.openrunner.agent`.

## 3. Add a Registration

Obtain a registration token from GitHub (**Settings -> Actions -> Runners -> New self-hosted runner**), then register the runner:

=== "Linux (`systemd`)"

    ```sh
    sudo -u openrunner openrunner configure \
      --unattended \
      --url https://github.com/<org>/<repo> \
      --token <token> \
      --registration <name>
    ```

=== "macOS (`LaunchAgent`)"

    ```sh
    OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml" \
      "$HOME/.local/bin/openrunner" configure \
      --unattended \
      --url https://github.com/<org>/<repo> \
      --token <token> \
      --registration <name>
    ```

=== "Windows"

    In PowerShell as an administrator:

    ```powershell
    openrunner configure --unattended --url https://github.com/<org>/<repo> --token <token> --registration <name>
    ```

Add more registrations by re-running `configure` with a different `--registration <name>`. All registrations under the same `data_dir` are served by a single OpenRunner process. A running service takes a new registration within a few seconds, without a restart.

## 4. Start the Service

=== "Linux (`systemd`)"

    ```sh
    sudo systemctl enable --now openrunner
    sudo systemctl status openrunner
    ```

=== "macOS (`LaunchAgent`)"

    ```sh
    launchctl kickstart -k "gui/$(id -u)/com.openrunner.agent"
    launchctl print "gui/$(id -u)/com.openrunner.agent"
    ```

=== "Windows"

    `install.ps1` already started the service:

    ```powershell
    openrunner status
    ```

In GitHub (**Settings -> Actions -> Runners**), confirm that your runner appears with status **Idle** and includes the `openrunner` label.

## 5. Run a Test Workflow

Create `.github/workflows/openrunner-smoke.yml` in the registered repository:

```yaml
name: OpenRunner smoke test
on: workflow_dispatch

jobs:
  smoke:
    runs-on: [self-hosted, openrunner]
    steps:
      - uses: actions/checkout@v4
      - run: echo "Running on ${{ runner.os }} ${{ runner.arch }}"
```

## Next Steps

- Review [Configuration](configuration.md) to tune `execution_mode`, `cache_max_size`, or `metrics_listen`.
- Review [Execution Modes](execution-modes.md) to see how `auto`, `host`, and `container` select host vs Docker execution.
- Review [Security and Hooks](security-and-hooks.md) to block fork pull requests on sensitive registrations or attach lifecycle hooks.
