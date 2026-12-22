# Changelog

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
