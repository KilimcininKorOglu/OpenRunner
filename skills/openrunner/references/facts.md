# OpenRunner facts

Every statement below has a source. "Docs" means the OpenRunner documentation (https://openrunner.keremgok.tr/, the same files are under `docs/` in the repository). "Source" means the OpenRunner code in https://github.com/KilimcininKorOglu/OpenRunner. A fact that changed between versions names the first version it holds for, so compare it with the version the inventory printed. "Measured" means a measurement on a real server; it holds for that server and must be measured again on another one.

Do not tell the user an OpenRunner behavior that is not in this file and that you did not measure in the current run.

## Process and registrations

1. One `openrunner run` process serves every registration under `data_dir/registrations/`. Each registration runs one job at a time and polls as `Busy` while it does. Without `max_concurrent_jobs` there is no limit over all registrations; that key exists only in versions after 1.2.1, and it counts the jobs of all registrations together (docs: `configuration.md`, "Limiting the Jobs of the Server"). To run N jobs of one repository at the same time, the repository needs N registrations. Docs: `protocol.md`, section 4.1, "OpenRunner deviation" and the measurement at commit 9f40d2d (a second job of a busy registration stayed queued for about 2 minutes, three registrations ran three jobs at once).
2. From version 1.1.0 on, a running service takes new, replaced and removed registrations and a changed `config.toml` within a few seconds, without a restart. Running jobs go on and keep the values they started with. `openrunner reload` applies both at once, prints the result and exits with 1 on an error. Only `data_dir`, `bin_link`, `metrics_listen`, `web_listen`, `reported_version` and every environment variable need a restart. Docs: `configuration.md`, "Applying Changes to a Running Service"; `cli.md`, "openrunner reload". Versions before 1.1.0 read `config.toml` and the registration list once, when they start, so there every change needs a restart. Source: tag `v0.1.3`, `crates/openrunner/src/app.rs`, `run_registrations`.
3. `systemctl restart openrunner` stops every running job of every registration on that server, so do it only when the service is idle. `openrunner update` stops no job from version 0.1.3 on: the running service takes no new job, waits for its running jobs without a time limit, and restarts itself on the new version. A version before 0.1.3 does not restart itself and needs one idle restart after the update. Docs: `updating-and-troubleshooting.md`, "Restarting the Service After Update". Measured: an update from 0.1.3 to 1.2.1 on an idle server with 9 registrations kept the process ID, and all 9 registrations listened for jobs again.
4. `openrunner configure` options: `--unattended`, `--url`, `--token`, `--pat`, `--name`, `--runnergroup`, `--labels`, `--no-default-labels`, `--work`, `--replace`, `--disableupdate`, `--ephemeral`, `--registration`. `ACTIONS_RUNNER_INPUT_TOKEN` replaces `--token`, so the token never appears in the process arguments. Docs: `cli.md`.
5. Default labels of a registration: `self-hosted`, the OS (`Linux` or `macOS`), the architecture (`X64` or `ARM64`) and the `label` config value (default `openrunner`). A workflow selects it with `runs-on: [self-hosted, openrunner]`. Docs: `cli.md`, `configuration.md`, `getting-started.md`. Measured: labels `self-hosted, Linux, X64, openrunner` on an x86_64 server.
6. Supported runner platforms: Linux x64, Linux arm64, macOS arm64. There is no Windows build. Docs: `index.md`.

## Configuration

7. `config.toml` path: `/etc/openrunner/config.toml` on Linux systemd installs, `$HOME/.config/openrunner/config.toml` on macOS LaunchAgent installs, or `OPENRUNNER_CONFIG`. Docs: `configuration.md`.
8. Every key can be overridden by `OPENRUNNER_<KEY>` in the service environment, and the environment always wins over the file. `OPENRUNNER_REGISTRATION_EXECUTION_MODES` and `OPENRUNNER_REGISTRATION_LIMITS` replace every matching `[registrations.*]` entry of the file. Docs: `configuration.md`. So read the unit's `Environment=` before you edit the file.
9. Unknown TOML keys are ignored without an error. Docs: `configuration.md`. A misspelled key therefore does nothing; verify the effect after the change is applied.
10. In TOML, a key written after a table header (`[registrations.x]`) belongs to that table. Global keys must stay above the first table header. TOML specification.
11. Per-registration overrides: `[registrations.<name>]` with `execution_mode`, `cpus` and `memory`. `cpus` and `memory` go to `docker create --cpus` and `--memory`, so they limit container jobs only. Docs: `configuration.md`.
12. `fork_pull_requests_disabled = ["<registration>", ...]` makes a job from a fork pull request fail in "Set up job" before any step. Docs: `security-and-hooks.md`.
13. `metrics_listen = "ip:port"` exposes `/metrics`; the gauge `openrunner_jobs_running` counts the running jobs of all registrations. Docs: `observability-and-maintenance.md`.

## Execution modes

14. `auto` (default): a job without `container:` and `services:` runs on the host; a job with `container:` or `services:`, and a Docker or Dockerfile action, runs through Docker. `host`: every job runs on the host, and `container:`, `services:` and Docker actions fail in "Set up job". `container`: every job runs in a container; a job without `container:` runs in `default_image` (default `ubuntu:24.04`). On a macOS server, `container:` and `services:` are refused in "Set up job" in every mode, so its jobs run on the host. Docs: `execution-modes.md`.
15. A job that runs in a container has the steps "Initialize containers" and "Stop containers"; a job that runs on the host has neither. Docs: `protocol.md` section 5 (host jobs omit them). Measured: a container-mode job listed both steps.
16. JavaScript actions get a Node.js runtime that OpenRunner downloads into `data_dir/externals`, on the host and in containers. Docs: `execution-modes.md`.

## Container jobs

17. The job container gets these mounts: the Docker socket `/var/run/docker.sock` (read-write), the work directory at `/__w`, the externals at `/__e` (read-only), the tool cache at `/__t`, the temp and actions directories, `/github/home` and `/github/workflow`. Source: `crates/openrunner-worker/src/container.rs`, `well_known_mounts` and the path translations.
18. Because the socket is mounted, `docker build`, `docker run` and `docker compose` work in a container job when the image has the Docker CLI. The Docker daemon runs on the host, so a container job can start any container on the host: the job container is no security boundary against the workflow code.
19. The workspace is `/__w/<repo>/<repo>` inside the job and under `data_dir/work/<registration>/` on the host. The Docker daemon resolves the source of a bind mount (`docker run -v <src>:<dst>`, `--mount type=bind`) on the host, so a workspace path given from inside the job names a host path that does not exist. `docker build` is not affected, because the CLI sends the build context over the socket. Derived from fact 17.
20. OpenRunner adds no `--user` to `docker create`. The job runs as the default user of the image, and the workflow's `container.options` string is passed to `docker create` as is (so `options: --user 1001` works). Source: `crates/openrunner-worker/src/containers_args.rs`, `create_arguments`. Measured: `ghcr.io/catthehacker/ubuntu:act-24.04` runs as `root` and has `sudo` and `apt-get`.
21. Files that a root job writes into shared directories stay owned by root on the host. Measured: a container job that ran `actions/setup-go` created `data_dir/cache/tools/go` as `root:root`; the directory's birth time fell inside that job's run, after the service start. This also measures fact 20 for that image: the job ran as root. From version 0.1.2 on, "Stop containers" gives the entries of the tool cache back to the service user, and the start of the service repairs what a stopped service left behind (docs: `execution-modes.md`, "Tool Cache Owner"). In an older version, a later host-mode registration runs as the service user and cannot write into that directory.
22. A job that runs as root ignores file permissions, so a test that removes write permission to force an error gets no error. Tests that guard this with a root check skip; tests without the guard fail.

## Host jobs

23. The systemd unit runs `openrunner run` as the `openrunner` user with `NoNewPrivileges=true`, `ProtectSystem=strict`, `ProtectHome=true`, `ReadWritePaths=<data_dir>` (newer units add `/etc/openrunner`) and `PrivateTmp=true`. Docs: `installation.md`, `security-and-hooks.md`. Measured on one server with `systemctl show openrunner`. A host job therefore cannot gain privileges (`sudo` fails), cannot install packages, can write only below the `ReadWritePaths`, and sees a private `/tmp`. An installation with `deploy/install.sh --host-sudo` (version 0.1.2 and later) turns this off with a drop-in and allows `sudo` in host jobs (docs: `installation.md`, "Host Jobs with `sudo`"); the inventory then shows `NoNewPrivileges=no`.
24. A host job uses the host's own tools. The host OS can differ from the GitHub-hosted Ubuntu image (for example AlmaLinux with `dnf`, no `apt-get`).

## Server operations

25. On an AlmaLinux 9 server reached as root, `sudo -u openrunner openrunner ...` failed with `command not found`, because sudo's `secure_path` does not contain `/usr/local/bin`. The full path `/usr/local/bin/openrunner` worked. Measured.
26. GitHub rejected new GitHub-hosted jobs on an account with "recent account payments have failed", while jobs on a self-hosted OpenRunner registration of the same account started and passed. Measured once, on 2026-12-20.
