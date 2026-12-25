# Security and Hooks

OpenRunner enforces strict credential permissions, TLS verification, secret masking, fork pull request controls, and pre/post-job host hooks.

## Fork Pull Request Protection

Public repositories registered on self-hosted runners should reject untrusted pull requests from forks. List registration names in `fork_pull_requests_disabled` (or `OPENRUNNER_FORK_PULL_REQUESTS_DISABLED`):

```toml
fork_pull_requests_disabled = ["public-repo"]
```

When a job's event payload originates from a fork repository on a listed registration, `Set up job` fails before executing any step with:

```text
Fork pull request jobs are disabled for this registration.
```

## Credential Storage and File Permissions

- All registration state files (`.runner`, `.credentials`, `.credentials_rsaparams`, `.service`, session keys) and installer-created `config.toml` files are written atomically via temporary files with mode `0600`.
- RSA registration keys are stored only per registration under `<data_dir>/registrations/<name>` with mode `0600`.
- Directory creation uses mode `0750` under `deploy/install.sh` (`openrunner:openrunner`).
- On Windows, the files inherit the access list of their directory: the service account, `SYSTEM`, and the administrators. OpenRunner refuses a credential file that another account can read. The RSA key of a registration is also encrypted for the machine, so a copy of the file is of no use on another one.

## Secret Masking

OpenRunner automatically masks:

- Job secrets from the job message, including multiline secret values.
- OAuth tokens and GitHub token inputs.
- Proxy credentials when a proxy URL contains userinfo.
- Values added dynamically during step execution via `::add-mask::<secret>`.

Masked values are replaced with `***` before log blocks are uploaded or streamed to live logs. `ACTIONS_STEP_DEBUG` and `ACTIONS_RUNNER_DEBUG` values are intentionally excluded from masking when explicitly enabled for diagnostics.

## Transport Layer Security (TLS)

- Uses `rustls` with `aws-lc-rs` cryptography and the operating system certificate store (`rustls-platform-verifier`).
- TLS session resumption is disabled.
- `update_url` strictly requires `https://` and refuses query strings or fragments. Release asset download URLs are also checked to require `https://`.
- HTTP requests refuse redirects that downgrade HTTPS or exceed 5 redirects during self-update.

## Host and Service Hardening

### Linux (`systemd`)

The unit file `deploy/openrunner.service` runs under the unprivileged `openrunner` user with systemd sandboxing directives:

- `ProtectSystem=strict`
- `ProtectHome=true`
- `ReadWritePaths=/var/lib/openrunner -/etc/openrunner`
- `NoNewPrivileges=true`
- `PrivateTmp=true`
- `ProtectKernelTunables=true`
- `ProtectControlGroups=true`
- `LockPersonality=true`
- `RestrictRealtime=true`

Host jobs run as the same user inside the same sandbox. A job of a host-mode registration can therefore change `config.toml`, the registrations, and the installed binaries. Container jobs get the Docker socket, through which they can reach the same files. Register OpenRunner only for repositories whose workflows you trust.

`deploy/install.sh --host-sudo` turns off `NoNewPrivileges`, `ProtectSystem`, `ProtectHome`, `ProtectKernelTunables`, `LockPersonality`, and `RestrictRealtime` with a drop-in, and gives the `openrunner` user passwordless `sudo` for all commands. Every job of a host-mode registration can then run commands as `root`. Use it only for registrations that run trusted workflows. Membership in the `docker` group already gives the `openrunner` user access equal to `root`. See [Host Jobs with `sudo`](installation.md#host-jobs-with-sudo).

On SELinux-enforcing distributions, `deploy/install.sh` labels `<data_dir>/versions` as `bin_t` so `systemd` can execute the binary without relaxing SELinux policy.

### Windows

The service and the jobs run as `NT AUTHORITY\NetworkService`, an account with few rights, unless you choose [another account](installation.md#account-of-the-service). Windows has no sandbox like the one of `systemd`. A job can therefore change `config.toml`, the registrations, and the installed binaries, and a job with an administrator account can change the whole machine. Register OpenRunner only for repositories whose workflows you trust.

### Prometheus Endpoint Binding

Bind `metrics_listen` to a loopback address (`127.0.0.1:9090` or `[::1]:9090`) so `/metrics` is not exposed directly on external network interfaces.

### Web Interface and MCP Server

Both are off by default. While they are on, these rules hold:

- `web_listen` takes only a loopback address. A reverse proxy on the same machine provides HTTPS for access from outside.
- `config.toml` holds only a hash of the password (PBKDF2 with SHA-256 and a salt) and of the MCP token (SHA-256 of a random token), because a host job can read this file.
- The service refuses requests for a host name that it does not know, and requests that another website sends from your browser.
- The answer to a wrong password comes after one second. Nobody is locked out, so an attacker cannot lock you out either.
- Sessions are only in memory. The session cookie is `HttpOnly`, `Secure`, and `SameSite=Strict`.
- Job logs and summaries are shown as text. HTML in them does not run, and images are not loaded.

See [Web Interface and MCP](web-interface.md), and read [Before You Give an AI Client Access](web-interface.md#before-you-give-an-ai-client-access) before you connect an AI client.

## Job Lifecycle Hooks

OpenRunner runs custom host scripts before and after every job when configured via environment variables in the runner environment (such as in the `systemd` unit override, `LaunchAgent` plist, or an `/etc/openrunner` env file).

| Environment Variable                | Stage Name        | When It Runs                                    |
|-------------------------------------|-------------------|-------------------------------------------------|
| `ACTIONS_RUNNER_HOOK_JOB_STARTED`   | `Set up runner`   | Before job container startup and workflow steps |
| `ACTIONS_RUNNER_HOOK_JOB_COMPLETED` | `Complete runner` | After workflow steps and container teardown     |

These variables hold for the jobs of every registration. To give one registration a hook of its own, set the variable in its [`extra_env`](configuration.md#environment-variables-for-the-jobs-of-one-registration). Its jobs then run only that hook, and the general one does not run. An empty value turns the hook off for the registration.

The web interface and MCP can change `extra_env`. Everyone with the password or the MCP token can therefore make the service run a script that is on the server.

### Supported Hook Script Extensions

Hook paths must point to an existing file with one of the supported extensions:

- `.sh`: Executed via `sh` / `bash` on the host.
- `.ps1`: Executed via PowerShell (`pwsh`) when available, otherwise via Windows PowerShell (`powershell`).
- `.js`: Executed via OpenRunner's Node.js 24 runtime (`<data_dir>/externals`). OpenRunner downloads the runtime when a hook needs it for the first time.

Hook scripts can write workflow commands (`GITHUB_ENV`, `GITHUB_PATH`, `::add-mask::`, `::warning::`, `::error::`) just like job steps. If a pre-job hook exits non-zero, the job fails cleanly without running workflow steps.
