# Changelog

## [Unreleased]

### Added
- The skill that moves a repository onto OpenRunner is now a plugin for Claude Code, Codex, OpenCode, Devin CLI, GitHub Copilot CLI and Antigravity. The README has the install command and the way updates arrive for each agent. The skill moved from `skills/openrunner/` to `plugins/openrunner/skills/openrunner/`. A copy in `~/.claude/skills/` gets no updates, so delete it after you install the plugin.

## [1.5.1] - 2026-12-26

### Fixed
- On Windows, the end of a job finds more of the programs that the job left running. Earlier versions could miss a program that gave back memory at that moment, and the program stayed open.

## [1.5.0] - 2026-12-26

### Added
- A server can add its registrations itself through a GitHub App of its own. You connect the server once from the web interface, with `openrunner app connect`, or with the MCP tool `connect_github_app`, and then choose the repositories on GitHub. The server adds a registration for each chosen repository within 5 minutes, and removes the one that it added when you take the repository out of the choice. It never changes a registration that you added with a token. `github_app_sync = false` turns the automatic registrations off.
- Windows `x64` and `arm64`. `install.ps1` installs OpenRunner as a Windows service that runs the jobs of all registrations on the machine, by default under the account `NT AUTHORITY\NetworkService`. `openrunner update`, the web interface and `auto_update` install later versions, and the running jobs end first. `container:`, `services:` and Docker actions do not run on Windows, as with the official runner. A job finds the programs that Git for Windows brings, such as the `gzip` that `actions/cache` needs, without a change of `PATH`.

### Changed
- The project moved to `github.com/Open-Runner/OpenRunner`. Links to the old address and `openrunner update` of earlier versions still work. The job images are now at `ghcr.io/open-runner/openrunner-job`. The images at `ghcr.io/kilimcininkoroglu/openrunner-job` stay, but they get no new builds. A server without `default_image` uses the new address after the update. Change the address in a workflow or in a `default_image` that names the old one.
- A job downloads up to four of its actions at the same time. "Set up job" takes less time for a job with several actions, and its log keeps the same lines in the same order.
- The clean-up of the action and tool caches at the end of a job no longer holds up the live logs and the lock renewals of the other jobs. During a clean-up, a directory whose name ends with `.evicted` and a number can show up in these caches.

### Fixed
- A `run` step in host mode shows the full path of its shell in the `shell:` line, as the official runner does. A shell that the machine does not have ends the step with `<shell>: command not found`. A step without `shell:` uses the `bash` of a directory that an earlier step added to `GITHUB_PATH`.
- In host mode, the directories of `GITHUB_PATH` stay in front of the search path when a step sets its own `PATH` in `env`. Earlier versions lost them in such a step. When the search path already starts with them, they are not added a second time.
- The files that a step writes to (`GITHUB_ENV`, `GITHUB_OUTPUT`, `GITHUB_STATE`, `GITHUB_PATH` and `GITHUB_STEP_SUMMARY`) can start with a byte order mark and can be UTF-16, as the official runner allows. A byte that is not valid UTF-8 no longer fails the step.
- In host mode, a job with `container:` or `services:` fails in the step "Initialize containers", as with the official runner. Earlier versions failed it in "Set up job", so steps with `if: always()` or `if: failure()` did not run. In a job with only `services:`, these steps run on the host.
- The annotation of a file whose name has a backslash shows the right file on Linux and macOS. On macOS, the path of an annotation can differ from the workspace in upper and lower case.
- `~` in a pattern of `hashFiles` works without the variable `HOME`: it is then the home directory that the system has for the user.
- An action finds an input whose name has letters outside `a`-`z`. The variable of the input `şehir` is now `INPUT_ŞEHIR`, as with the official runner. Earlier versions left such letters in lower case.
- The file of a problem matcher, `action.yml` and `.git/config` can start with a byte order mark and can be UTF-16, as the official runner allows. A problem matcher file without content no longer fails the step.
- The owners of two problem matchers are the same when they differ only in upper and lower case, also with letters outside `a`-`z`. The same holds for the address of the repository in `.git/config`, which decides whether an annotation gets its file.

## [1.4.0] - 2026-12-24

### Added
- `.deb` and `.rpm` packages for Linux `x64` and `arm64`. One command installs OpenRunner and starts the service. `openrunner update`, the web interface and `auto_update` install later versions as before. A removal keeps the registrations and the settings, and `apt purge` deletes them.
- Homebrew cask for Apple Silicon Macs. `brew install --cask KilimcininKorOglu/tap/openrunner` installs OpenRunner and starts the service. An upgrade lets the running jobs end first. A removal keeps the registrations and the settings, and `brew uninstall --zap openrunner` moves them to the Trash.
- Job images with the common build tools for `x64` and `arm64`: `ghcr.io/kilimcininkoroglu/openrunner-job` with the tags `full`, `go`, `rust`, `node`, `python`, `php`, `java` (also for Kotlin), `dotnet` and `swift`.
- `extra_env` under `[registrations.<name>]` gives the jobs of one registration environment variables of their own, as the `.env` file of the official runner does. A registration can also get a hook of its own this way. The web interface, MCP and `openrunner set` can change it, and no restart is needed.

### Changed
- When a newer version of a job image arrives, OpenRunner removes the old version after the job, so old versions no longer fill the disk. It removes only images that a job used, and never one that has a tag or that a container uses.
- A server without `default_image` uses the `full` job image and no longer `ubuntu:24.04`. It downloads about 700 MB when it needs the image for the first time. `default_image = "ubuntu:24.04"` brings the old image back. A server that sets `default_image` keeps its image.
- Problem matchers read a log line with its color codes, as the official runner does. A matcher whose pattern does not allow for color codes no longer finds an error in a colored line. Turn the colors of the tool off to get its annotations.

### Fixed
- In the pattern of a problem matcher, `\d`, `\w`, `\s` and `\b` follow the rules of the official runner and no longer accept digits, letters and spaces outside ASCII. `[` inside a set is a plain character, and `[a-z-[aeiou]]` takes the second set away from the first.
- A problem matcher drops a line or column number above 2147483647, as the official runner does.
- When a problem matcher finds a line but its message is empty or its severity is unknown, the next matcher gets the line.
- `actions/setup-dotnet` and other actions whose problem matcher looks ahead or behind in its pattern run. Earlier versions failed the step with "look-around, including look-ahead and look-behind, is not supported".

## [1.3.0] - 2026-12-24

### Added
- Local cache server. With `cache_server = true`, the jobs keep the caches of `actions/cache`, `setup-node`, Docker builds with `type=gha` and similar tools on the disk of the server and not at GitHub. No workflow change is needed. It is off by default. `cache_server_max_size` (default 20 GB) limits the caches of all repositories together, and a registration can have its own `cache_server` value. The first jobs after the change find no cache.
- `max_concurrent_jobs` limits the jobs that run at the same time on the whole server, over all registrations. The other jobs wait in the queue of GitHub. A registration that waits longer than 30 seconds shows as offline on GitHub until there is space.
- `min_free_disk` stops new jobs while the disk of the data directory or of Docker has less free space than this value.
- `openrunner settings` lists the settings, and `openrunner set` changes one. A running service uses the change at once.
- `openrunner list` shows the registrations on the machine, also while the service is stopped. `openrunner status` shows what the running service does.
- `openrunner doctor` looks for what keeps the machine from running jobs: the settings, the data directory, the service, Docker, SELinux, the connection to GitHub and each registration.
- With `auto_update = true` the service looks for a new version once a day and installs it. The running jobs end before the restart. It is off by default.
- With `log_format = "json"` each line of the service log is one JSON object. The lines about the start and the end of a job have the job and its result in their own fields.

### Changed
- When a job on the host ends, "Complete job" ends the programs that the job started and that still run. A program that must continue to run, for example one that starts with `nohup ... &`, has to start with `RUNNER_TRACKING_ID=""` in front of the command. On macOS, the programs of the system, such as `/bin/sleep`, are not found and continue to run.
- On macOS, the service and its jobs run without the processor and disk limits of a background process. An existing install gets this after one run of the new `deploy/install-macos.sh`.

### Fixed
- `actions/cache/save`, `actions/cache/restore` and other actions whose script or Dockerfile lies above the directory of the action run. Earlier versions refused them.
- A job on the host can open more files at the same time. Earlier versions kept the low limit of the service manager (256 on macOS, 1024 on Linux), so large builds and tests failed with "Too many open files".
- An error in `config.toml` no longer writes the wrong line to the service log, because that line can hold the hash of a password.
- A second run of `deploy/install-macos.sh` no longer fails with "Bootstrap failed: 5" and leaves the service stopped.
- A live log connection that GitHub closed and that the service opened again is a warning in the service log and no longer an error.

## [1.2.1] - 2026-12-23

### Added
- A workflow step or a composite action can use an action of its own repository without a checkout: `uses: $/path/to/action`.
- The job log marks the start and the end of each step inside a composite action, with its name, result and time, when GitHub asks for it. The web interface shows these steps as open parts of the log.
- When GitHub turns it on for a job, the steps of a nested composite action get the repository and the ref of that action in the `github` context.
- With step debug logging on, the job log shows how each expression is evaluated: the expression, the value of each part and the result. It also shows when the condition of each step inside a composite action is evaluated, and when that step starts and ends.
- A request that is sent again after a failure carries the `X-Is-Retry` header.

### Changed
- Every JavaScript action and every `.js` job hook runs on Node.js 24, also when the action asks for Node.js 12, 16 or 20. The variables that chose the version have no effect any more. The service deletes the Node.js 20 directories of earlier versions when it starts.
- A registration of github.com that GitHub moved to new settings no longer goes back to its old settings when it cannot connect. The service writes an error and tries again every minute.

### Fixed
- An action in a private repository can be downloaded. Earlier versions requested the archive of most actions without a token, so GitHub answered 404, and downloads of public actions counted against the rate limit of the IP address.
- A token that GitHub sends to download an action is hidden in the job log.
- A short GitHub outage (429, 502, 503 or 504) or network error no longer ends the attempt to connect, to wait for a job, to take or complete a job, or to look up an action. The request is sent again up to three times.
- When a job is cancelled while a composite action runs, the steps of that action with `always()` or `cancelled()` run to their end. `cancelled()` inside a composite action now asks for the status of the job.
- When the service stops while a composite action runs and that action has more steps, the job ends as cancelled and not as failed.
- The `defaults.run` settings of a job no longer change the directory or the shell of the steps inside a composite action.
- When a workflow step with a composite action reaches its `timeout-minutes`, the step inside it fails with a timeout error and no longer counts as cancelled.
- The pre scripts of actions inside a composite action run, and their post scripts get the inputs, the environment and the outputs of that action.
- The steps of a composite action see the variables that earlier steps changed, and get the correct `github.action_repository`, `github.action_ref` and `github.action_path`.
- A composite action continues with its `always()` and `failure()` steps after a step that could not start, and writes the error of a failed step only once.
- An output that the pre or post script of an action writes no longer changes the outputs of its main step.
- The web interface and the MCP server show the summaries of the steps inside composite actions.
- A `.js` job hook works on a new install. The service downloads Node.js for it.
- The environment variables that say if a registration belongs to github.com or to another server have an effect.

## [1.2.0] - 2026-12-22

### Added
- MCP server for AI clients such as Claude Code. Its 13 tools do what the web interface does: show registrations, jobs, logs and summaries, cancel a job, change settings, add and remove registrations, install a new version, and restart the service. It is off by default. To turn it on, set `web_listen` and `mcp_token_hash`.
- `openrunner mcp-token` makes the token for the MCP server and prints the line for the config file. The token is shown once, and the config file holds only its hash.
- The web interface can add and remove registrations. You type the GitHub token each time, and the service does not save it. A removal also deletes the values of that registration in the config file.
- The web interface can install a new version. While `web_listen` is set, the service looks for a new version once a day. It installs one only when you ask for it, and restarts after the running jobs.

### Changed
- The web interface, the MCP server and `/metrics` answer from the start of the service, while it still cleans up after an earlier run. The log names the clean-up, and each registration shows as starting. Jobs wait until the clean-up ends.
- `deploy/install.sh` now points `/usr/local/bin/openrunner` at a link in the data directory, so that the service can install a new version itself. An existing Linux install gets this after one run of the new script. `openrunner update` does not change it.
- `web_listen` needs a login, an MCP token, or both. The part without its secret is not served.
- The documentation site moved to https://openrunner.keremgok.tr/. The old address redirects to it.

### Fixed
- The service no longer ends when every registration has failed. It tries each failed registration again every minute, so you can still remove a broken one in the web interface.

## [1.1.0] - 2026-12-22

### Added
- Web interface in English and Turkish, with a light and a dark theme. It shows the state of each registration, the running and the ended jobs, and the log of a running step live. It is off by default. To turn it on, set `web_listen` to a loopback address, `web_admin_user`, and `web_admin_password_hash`. For access from another host, put an HTTPS reverse proxy in front of it and set `web_url`.
- The web interface can cancel a running job, change the settings of the config file, and restart the service after the running jobs.
- `openrunner web-password` makes the password hash for the web interface.
- Job history: while the web interface is on, the service keeps the step logs and the step summaries of each job. `history_max_days` (default 90) and `history_max_size` (default 5 GB) limit it, and the oldest jobs go first.
- A running service takes changed settings without a restart. `openrunner reload` applies a change at once and prints the result.
- A running service takes registrations that `openrunner configure` adds or replaces and lets go of those that `openrunner remove` deletes, without a restart.
- `log_level` now sets which lines the service writes to its log. Before this version, the setting had no effect.

### Changed
- `openrunner run` without a registration no longer fails. The process stays up and waits for the first registration.
- The systemd unit lets the service write `/etc/openrunner`, because the web interface saves the settings there. An existing Linux install gets this after one run of `deploy/install.sh` and `systemctl restart openrunner`. `openrunner update` does not change the unit.

### Fixed
- `openrunner configure` refuses a registration name that starts with `.`. Such a registration was added on GitHub, but it never took a job.
- After `openrunner configure --replace`, the old registration no longer deletes or overwrites the files of the new one when it ends.
