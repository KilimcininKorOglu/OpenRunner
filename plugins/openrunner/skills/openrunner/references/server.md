# Server procedures

`HOST` is the SSH host alias the user gave. `OWNER/REPO` is the repository. `NAME` is a registration name. Run every command from the local machine. The server may have no `rg`, Python or Ruby, so the remote parts use POSIX shell tools only (`sed`, `awk`, `tr`, `find`, `stat`) plus `systemctl`, `docker` and `curl`.

These procedures are for a Linux server. On a Windows server run none of them: give the user the `openrunner configure` command for PowerShell as an administrator, and check the result with the runner list of the repository.

Wrap every SSH call as `ssh -o BatchMode=yes -o ConnectTimeout=15 HOST '...'`. `BatchMode` makes a missing key fail at once instead of waiting for a password prompt. Pipe every output you show the user through `sed -E 's/([0-9]{1,3}\.){3}[0-9]{1,3}/<IP>/g'`.

## 1. Connection test

```sh
ssh -o BatchMode=yes -o ConnectTimeout=15 HOST 'id -un; uname -sm; . /etc/os-release 2>/dev/null && echo "$PRETTY_NAME"'
```

Exit code 0 means the SSH path is usable. Any other exit code: show the user the error line and continue on the no-SSH path.

## 2. Read-only inventory

One SSH call. It changes nothing on the server.

```sh
ssh -o BatchMode=yes -o ConnectTimeout=15 HOST '
bin=$(command -v openrunner 2>/dev/null || echo /usr/local/bin/openrunner)
echo "== binary"; "$bin" --version 2>&1
echo "== unit"; systemctl show openrunner -p ActiveState -p User -p NoNewPrivileges -p ProtectSystem -p ProtectHome -p ReadWritePaths -p PrivateTmp 2>&1
echo "== unit environment names"; systemctl show openrunner -p Environment --value 2>&1 | tr " " "\n" | sed -n "s/=.*//p"
unit_env() { systemctl show openrunner -p Environment --value 2>/dev/null | tr " " "\n" | sed -n "s/^$1=//p"; }
cfg=$(unit_env OPENRUNNER_CONFIG); cfg=${cfg:-/etc/openrunner/config.toml}
echo "== config $cfg"; stat -c "%U:%G %a" "$cfg" 2>&1; cat "$cfg" 2>&1
data=$(unit_env OPENRUNNER_DATA_DIR)
[ -n "$data" ] || data=$(sed -n "s/^data_dir *= *\"\(.*\)\"/\1/p" "$cfg" 2>/dev/null)
data=${data:-/var/lib/openrunner}
echo "== registrations in $data"
for f in "$data"/registrations/*/.runner; do
  [ -f "$f" ] || continue
  echo "$(basename "$(dirname "$f")") $(tr -d "\r" < "$f" | sed -n "s/.*\"gitHubUrl\" *: *\"\([^\"]*\)\".*/\1/p")"
done
echo "== resources"; nproc; free -m | sed -n 2p; df -h "$data" | tail -1
echo "== docker"; docker info --format "{{.ServerVersion}}" 2>&1
echo "== root-owned shared dirs"; find "$data" -maxdepth 3 -user root -not -path "*/versions/*" 2>/dev/null
'
```

Record from the output: the binary version, the unit `User` and hardening values, any `Environment=` keys that start with `OPENRUNNER_` (they override the file, see facts 8), the global `execution_mode` (missing means `auto`), `default_image` (when it is missing, facts 14 and 30 name the default of the version), `label` (missing means `openrunner`), `fork_pull_requests_disabled`, `metrics_listen`, every `[registrations.*]` table, the registration names with their repository URLs, CPU count, total and available memory, free disk, Docker version, and root-owned shared directories (facts 21).

## 3. Tool probes

Probe the commands that the workflow steps call (the list from Step 2 of the skill). Replace `TOOLS` with that list.

In the job image (container mode). Probe only when the image is already on the server, because `docker run` downloads a missing image, and an image like `catthehacker/ubuntu` is several GB:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=15 HOST '
img=IMAGE
docker image inspect "$img" --format "{{.Size}}" >/dev/null 2>&1 || { echo "image not present: $img"; exit 0; }
docker run --rm --entrypoint sh "$img" -c "id -un; for t in TOOLS; do command -v \$t >/dev/null || echo missing: \$t; done; echo probe_done"
'
```

To check that a missing tool can be installed, run the install in a throwaway container. `--rm` deletes the container and everything the install wrote into it:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=15 HOST 'docker run --rm IMAGE sh -c "apt-get update -qq >/dev/null 2>&1 && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq PACKAGES >/dev/null 2>&1; echo install_exit=\$?"'
```

On the host (host mode). Probe as the service user, never as root, because a host job runs as that user:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=15 HOST '
as_user() { if [ "$(id -u)" = 0 ]; then runuser -u openrunner -- "$@"; else sudo -n -u openrunner "$@"; fi; }
as_user sh -c "for t in TOOLS; do command -v \$t >/dev/null || echo missing: \$t; done; echo probe_done"
'
```

## 4. Idle check

Needed only before a restart (section 7). The service may restart only when no job runs on any registration of the server (facts 3).

With `metrics_listen` set:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=15 HOST 'curl -s http://METRICS_LISTEN/metrics | awk "/^openrunner_jobs_running /{print \$2}"'
```

`0` means idle. Without metrics, ask GitHub for every registration URL from the inventory (repository URLs use `repos/OWNER/REPO`, organization URLs use `orgs/ORG`):

```sh
gh api repos/OWNER/REPO/actions/runners --jq '.runners[] | {name, status, busy}'
```

Idle means every runner of every registration of the server shows `"busy": false`.

When the server is busy, wait with one bounded background loop that polls every 30 seconds for at most 60 minutes, then report and stop if it is still busy.

## 5. Config edit

Edit the file locally with the file tools, never with `sed` or a heredoc on the server. The commands below and in section 7 use the default path `/etc/openrunner/config.toml`. When the inventory printed another path after `== config`, use that path in every command.

```sh
stamp=$(date +%Y%m%d-%H%M%S)
ssh -o BatchMode=yes -o ConnectTimeout=15 HOST "cp -p /etc/openrunner/config.toml /etc/openrunner/config.toml.bak-$stamp && ls -l /etc/openrunner/config.toml.bak-$stamp"
work=$(mktemp -d /tmp/openrunner-cfg.XXXXXXXX)
scp -q HOST:/etc/openrunner/config.toml "$work/config.toml"
```

Edit `$work/config.toml`:

- Global keys (`execution_mode`, `default_image`, `fork_pull_requests_disabled`) stay above the first `[registrations.*]` header (facts 10).
- Add one table per new registration only when it needs a value that differs from the global one:

```toml
[registrations.NAME]
execution_mode = "host"   # only when it differs from the global execution_mode
cpus = 2                  # container jobs only
memory = "2GB"            # container jobs only
```

- For a public repository, add every registration name of that repository to `fork_pull_requests_disabled`.
- When the unit sets an `OPENRUNNER_*` variable for a key you change, the file edit has no effect (facts 8). Stop and ask the user before you touch the unit.

Upload with the owner and mode the inventory recorded (`stat -c "%U:%G %a"`), and replace the file in one rename:

```sh
scp -q "$work/config.toml" HOST:/etc/openrunner/config.toml.new
ssh -o BatchMode=yes -o ConnectTimeout=15 HOST 'cd /etc/openrunner && chown OWNER_GROUP config.toml.new && chmod MODE config.toml.new && mv config.toml.new config.toml && stat -c "%U:%G %a" config.toml'
rm -r "$work"
```

## 6. Registration

Request one registration token per registration (a token expires after one hour). The token goes from `gh` to the server on stdin and reaches `openrunner` only through `ACTIONS_RUNNER_INPUT_TOKEN`, so it is never printed and never appears in a process argument list. Run it in zsh or bash with `pipefail`, so a failed token request stops the command.

```sh
set -o pipefail
gh api -X POST repos/OWNER/REPO/actions/runners/registration-token --jq .token \
| ssh -o BatchMode=yes -o ConnectTimeout=15 HOST '
IFS= read -r t; [ -n "$t" ] || { echo "empty token" >&2; exit 1; }
export ACTIONS_RUNNER_INPUT_TOKEN="$t"; unset t
if [ "$(id -u)" = 0 ]; then
  sudo -u openrunner --preserve-env=ACTIONS_RUNNER_INPUT_TOKEN /usr/local/bin/openrunner configure --unattended --url https://github.com/OWNER/REPO --name NAME --registration NAME
else
  sudo -n -u openrunner --preserve-env=ACTIONS_RUNNER_INPUT_TOKEN /usr/local/bin/openrunner configure --unattended --url https://github.com/OWNER/REPO --name NAME --registration NAME
fi
echo "configure_exit=$?"
'
```

Use the binary path from the inventory. Use the full path, because sudo's `secure_path` can miss `/usr/local/bin` (facts 26). A non-root SSH user needs passwordless sudo for this; without it, list the command for the user.

Name the registrations `<server>-<repo>` and, for parallel ones, `<server>-<repo>-2`, `<server>-<repo>-3` and so on. Keep any name that already exists for this repository. A name that GitHub already knows needs `--replace` (docs: `updating-and-troubleshooting.md`).

## 7. Apply and verify

The version from the inventory and the changed keys decide the way (facts 2).

Version 1.1.0 or later, and no changed key that needs a restart: no restart and no idle check. The reload applies the config edit and the new registrations at once, and running jobs go on:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=15 HOST '/usr/local/bin/openrunner reload; echo "reload_exit=$?"; sleep 8; journalctl -u openrunner --since "-60s" --no-pager -o cat | tail -40'
gh api repos/OWNER/REPO/actions/runners --jq '.runners[] | {name, status, busy, labels: [.labels[].name]}'
```

The socket of the service is open only to the service user and `root`; as another SSH user, run the command with `sudo -n -u openrunner`. Expected: `reload_exit=0`, one `[NAME] Listening for Jobs` line per new registration, and every registration of this repository `online` with the expected labels. When the reload reports an error, the service keeps its old settings: restore the backup of section 5, reload again and report both outputs.

A version before 1.1.0: propose `openrunner update` to the user first, because the new version needs no restart for later changes. From 0.1.3 on the update stops no job (facts 3). It also takes the config edit and the new registrations, since the service starts again:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=15 HOST '/usr/local/bin/openrunner update; echo "update_exit=$?"'
```

Then wait with one bounded background loop until the log shows `Listening for Jobs` for every registration.

When the user declines the update, or a changed key needs a restart, run the idle check of section 4 directly before the restart:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=15 HOST 'systemctl restart openrunner; sleep 8; systemctl is-active openrunner; journalctl -u openrunner --since "-60s" --no-pager -o cat | tail -40'
gh api repos/OWNER/REPO/actions/runners --jq '.runners[] | {name, status, busy, labels: [.labels[].name]}'
```

Expected: `active`, one `[NAME] Listening for Jobs` line per registration of the server, and every registration of this repository `online` with the expected labels.

When the service does not come back `active`, restore the backup, restart again and report both outputs:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=15 HOST 'cp -p /etc/openrunner/config.toml.bak-STAMP /etc/openrunner/config.toml && systemctl restart openrunner; sleep 8; systemctl is-active openrunner'
```
