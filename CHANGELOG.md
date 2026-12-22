# Changelog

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
