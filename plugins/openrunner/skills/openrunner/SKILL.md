---
name: openrunner
description: >
  Moves the GitHub Actions jobs of the current repository onto a self-hosted
  OpenRunner runner (github.com/Open-Runner/OpenRunner). It scans every
  workflow and the test code, reads which runners the repository has on GitHub,
  measures the runner server over SSH when the user gives a connection, tells the
  user what breaks in container mode and in host mode before the user picks one,
  then changes the workflow files for that mode and, with the user's approval,
  registers the repository, sets the execution mode, adds parallel registrations
  and applies the change to the running service. On a server that is connected
  with its GitHub App, the user chooses the repository on GitHub and no command
  runs on the server. Without SSH it lists the server commands in the report. Use it whenever the user calls
  the openrunner skill, mentions OpenRunner, wants CI on their own or a self-hosted
  runner, says GitHub Actions minutes, billing or a spending limit block the
  builds ("dakika bitti", "faturalama engeli", "kendi runner'ımda çalışsın",
  "self-hosted runner'a geçir"), or asks how many OpenRunner jobs run at once.
  Not for developing, debugging or releasing OpenRunner itself, not for writing
  new workflows from scratch, and not for the official actions/runner.
license: MIT
metadata:
  author: KilimcininKorOglu
  version: "1.3.0"
  category: devops
argument-hint: ""
---

# OpenRunner

OpenRunner implements the GitHub Actions self-hosted runner protocol in Rust. One `openrunner run` process serves many registrations. A job runs either directly on the server ("host") or in a Docker container ("container"). This skill moves one repository onto it, from the first scan to a verified run.

Two reference files hold the details:

- `references/facts.md`: every OpenRunner behavior this skill relies on, each with its source. Read it before Step 3. Tell the user no OpenRunner behavior that is not in that file and that you did not measure in this run, because the user acts on what the report says.
- `references/server.md`: the exact SSH commands for the inventory, the probes, the idle check, the config edit, the registration, and the reload, update or restart that applies them. Read it before Step 3.

## Ground rules

- Write to the user in the user's language. The skill text is English; the report is not.
- AskUserQuestion and Read are the names of tools in Claude Code. In another agent, use its own tool for the same purpose. Without a tool for questions, write the question with its options as your message, end the turn and wait for the answer.
- Reading the server needs no approval. Every server change (config edit, new registration, update, restart) needs the user's approval in this run, asked with AskUserQuestion that lists each change. The user wants to see what changes on a shared machine before it changes.
- Never print a registration token, `.credentials` or `.credentials_rsaparams`. The token travels on stdin only (`references/server.md`, section 6).
- From version 1.1.0 on, a new registration or a config edit needs no restart (facts 2). Never ask for one there, except for a key that facts 2 names.
- A restart stops every running job of every repository on that server. When one is needed, restart only after the idle check of `references/server.md`, section 4 passes.
- Label every number in the report as measured or documented. A value you could not measure is "not measured", with the reason.
- Show server output to the user with IP addresses masked (`sed -E 's/([0-9]{1,3}\.){3}[0-9]{1,3}/<IP>/g'`), and show environment variable names, never their values: a proxy URL in the service environment can hold a password.
- Use the project's own conventions for commits, task tracking and documentation files. If the user has a commit skill or rule, commit through it.

## Step 1: Check the repository

```sh
git remote -v
gh repo view --json nameWithOwner,visibility,defaultBranchRef --jq '{nameWithOwner, visibility, branch: .defaultBranchRef.name}'
find .github/workflows -maxdepth 1 -type f \( -name '*.yml' -o -name '*.yaml' \)
find .github/actions -name 'action.y*ml' 2>/dev/null
```

Stop and tell the user when there is no GitHub remote or no workflow file. Record the visibility: a public repository needs fork pull request protection (facts 12).

## Step 2: Scan the project

Read every workflow file and every local action (`.github/actions/*/action.y*ml`) completely, with the Read tool. A pattern search alone misses context such as a step that installs a tool for a later step, and it misses commands: a search for known tool names did not find a `gh release download` line in a real workflow. While you read, write down every external command of every `run` block; these fill the Commands column below. Go one level down: when a `run` line calls a script of the repository (`bash scripts/x.sh`, `./tools/y`) or a `make` target, read that script or the Makefile recipe and add the commands it calls. Always add `git`, `bash`, `tar`, `gzip` and `curl`, because actions and steps use them without naming them in a `run` line, and in container mode also `sudo` and `apt-get`, because the install steps of Step 5 use them.

Then run the searches below to make sure no case is missed; read the lines around each hit.

```sh
rg -n --hidden 'runs-on:|container:|services:|max-parallel|matrix:|uses: docker://' .github
rg -n --hidden '\bsudo\b|apt-get|\bapt |\bdnf\b|\byum\b|apk add|brew install|choco ' .github
rg -n --hidden 'docker (run|build|compose|buildx|cp)|docker-compose|--volume|--mount|\s-v\s' .github
rg -n --hidden '/home/runner|/opt/hostedtoolcache|/Users/runner|runner\.os|windows-|macos-|matrix\.os' .github
rg -n --hidden 'pull_request_target|pull_request:|workflow_dispatch|release:' .github
rg -n --hidden 'using:\s*.?docker' .github
rg -n --hidden 'actions/cache|actions/setup-|\bcache:|type=gha|sccache|rust-cache' .github
rg -n --hidden '(main|pre|post|image):\s*.?\.\./' .github
```

For each `uses:` of a remote action, check whether it is a Docker action: `docker://` in the reference, or `runs.using: docker` in its `action.yml` (`gh api "repos/OWNER/ACTION/contents/action.yml?ref=REF" --jq .content | base64 -d`; keep the quotes, because zsh reads an unquoted `?` as a glob and stops). Docker actions need Docker on the runner. For an action in a subdirectory (`OWNER/ACTION/SUBDIR@REF`), read `SUBDIR/action.yml`. In every `action.yml` you read, look for a `main`, `pre`, `post` or `image` path that starts with `../`, and in a composite action for a step that uses `actions/cache/save` or `actions/cache/restore`: a server of version 1.2.1 or older fails such a step (facts 29).

Scan the test code for tests that depend on the user ID, because a container job usually runs as root and root ignores file permissions (facts 20, 22):

```sh
rg -n 'Geteuid|Getuid|geteuid|getuid|process\.getuid|\$EUID|id -u' --glob '*test*' --glob '*spec*' --glob '**/test*/**' --glob '**/spec*/**' --glob '*.rs' .
rg -n 'Chmod\(|os\.chmod|fs\.chmod|set_permissions|chmod [0-7]{3}' --glob '*test*' --glob '*spec*' --glob '**/test*/**' --glob '**/spec*/**' --glob '*.rs' .
```

The directory globs find test files whose own name has no `test`, and `*.rs` finds Rust unit tests, which live inside the source files. In a `.rs` hit outside a test directory, count only code under `#[cfg(test)]`.

Read each hit. A test guarded by a root check skips as root: the job passes, but that test no longer runs. A test without the guard fails as root.

Build this table, one row per job:

| Field                 | What to record                                                                                 |
|-----------------------|------------------------------------------------------------------------------------------------|
| Workflow and job      | file name and job id                                                                           |
| `runs-on`             | the label, or the matrix expression and its values                                             |
| Job count             | the matrix size: the product of the axes, plus `include`, minus `exclude`; note `max-parallel` |
| Container use         | `container:`, `services:`, Docker actions, `docker` commands                                   |
| Root use              | `sudo`, package manager installs                                                               |
| Workspace bind mounts | `docker run -v` or `--mount` with `$PWD`, `$GITHUB_WORKSPACE` or `${{ github.workspace }}`     |
| Dependency caches     | `actions/cache`, its `save` and `restore`, `setup-*` caches, `type=gha`; `../` action paths    |
| Platform              | Linux, Windows or macOS                                                                        |
| Commands              | every external command the `run` steps call (`gh`, `upx`, `jq`, `zip`, `make`, compilers)      |
| Trigger               | `push`, `pull_request`, `pull_request_target`, `release`, `schedule`, `workflow_dispatch`      |

Also count the jobs of the widest stage: the largest number of jobs that can run at the same time after their `needs` are met. Step 4 uses it to size the parallel registrations. A matrix built at run time (`fromJson(needs.<job>.outputs.<name>)`) has no size in the file: count it from what the producing job reads, for example the files it lists.

## Step 3: Find the runner, then measure the server

Do not look for the server yourself. A host alias in `~/.ssh/config` says nothing about where OpenRunner runs: the server can be this computer, a machine at home, or a host under any name. GitHub knows which runners the repository has, so read that first:

```sh
gh api repos/OWNER/REPO/actions/runners --jq '.runners[] | {name, status, busy, labels: [.labels[].name]}'
```

- **The repository has a runner** with the label of the server (default `openrunner`): the move needs no new registration. Record its name and status.
- **The repository has no such runner**: one must be added in Step 6. Tell the user the two ways (facts 33): on a server with version 1.5.0 or later that is connected with its GitHub App, the user chooses the repository for that App on GitHub and the server adds the registration itself; on every version, a registration is added on the server with a token.

Then ask the user with AskUserQuestion whether you may measure the server over SSH. The options are "No SSH" and "Over SSH", and for the second one the user types the host name. Do not offer names from `~/.ssh/config`. The measurement makes the report exact (mode, image, missing commands), and the move works without it.

With a host name:

1. Run the connection test (`references/server.md`, section 1). If it fails, show the error line and continue on the no-SSH path.
2. Run the read-only inventory (section 2).
3. Probe every command from the Step 2 table in the job image and, as the service user, on the host (section 3).

Stop when OpenRunner is not installed on the server, and point the user to the Quick Start (https://openrunner.keremgok.tr/getting-started/). Installing OpenRunner is not part of this skill.

Without SSH: use the documented defaults from `references/facts.md` (`auto` mode, the default image of facts 14 and 30, label `openrunner`) and mark every server value "not measured".

Work out the effective mode that this repository's registrations would get today: the `[registrations.<name>]` value, else the unit's `OPENRUNNER_EXECUTION_MODE`, else the global `execution_mode`, else `auto` (facts 8, 14).

## Step 4: Report, then ask

Show the report before any question, so the user sees the problems before choosing. Keep it to what the scan found; leave out a section that has no finding.

1. **Jobs**: how many jobs can move, and which cannot (Windows jobs unless a Windows server with version 1.5.0 or later has the repository, facts 6; macOS jobs unless the server is Apple Silicon), with the reason.
2. **Container mode**: the commands missing from the image and the install steps they need; workspace bind mounts that break (facts 19); tests that skip or fail as root (facts 22); the Docker socket in every job (facts 18); root-owned files in shared directories (facts 21).
3. **Host mode**: every `sudo` and package install that fails (facts 23); every `container:`, `services:` and Docker action, because each of them fails (facts 14); the commands missing on the host; the host OS and its package manager; state that stays on the server between jobs; programs that a step leaves in the background (facts 25); root-owned shared directories that a host job cannot write (facts 21).
4. **Server**: the effective mode today and the config change each choice needs; for a public repository, the fork protection entry (facts 12). When the effective mode is `auto` and the server will not change (no SSH, or the user declines), container mode is still possible from the project side: a job with a `container:` key runs in Docker under `auto` and `container`, and fails under `host` (facts 14).
5. **Dependency caches**: compare the server version with facts 28 and 29. On version 1.2.1 or older, name every job that fails because of `actions/cache/save`, `actions/cache/restore` or another action path that starts with `../`; such a job moves only after the server runs a newer version, or when the workflow can use `actions/cache` instead. On version 1.3.0 or older, do the same for each job with `actions/setup-dotnet` (facts 32); there the job image `dotnet` can replace the action. Say where the caches stay: at GitHub by default, or on the server when `cache_server` is on. On a newer version with the setting off, name the setting and that it holds for every registration of the server; change it only when the user asks for it. When the version is not measured, say that both points depend on it.
6. **Parallel jobs**: the widest stage, and that one registration runs one job at a time (facts 1).

Then ask with AskUserQuestion, one decision per question:

- **Mode.** Recommend container unless the report found a container blocker that the project cannot fix: a container job leaves nothing on the server, keeps `sudo` and package installs working, and runs `container:` and `services:` jobs. Recommend host when only host mode runs every job. Name in each option the problems that choice brings.
- **Parallel registrations.** Recommend `N = min(widest stage, CPU count / 2, available memory in GiB / 2)`, rounded down, at least 1. In container mode also propose `cpus = CPU count / N` and `memory = 80 % of total memory / N` per registration, so parallel jobs cannot starve each other. Say these are starting values.
- **Jobs that cannot move**, only when there are some: keep them on GitHub-hosted runners (they still use GitHub minutes) or leave them out of this change.

## Step 5: Change the project

Make the changes for the chosen mode. Keep each change as small as the problem.

Both modes:

- Replace each Linux GitHub-hosted label (`ubuntu-latest`, `ubuntu-24.04` and the like) with `[self-hosted, LABEL]`, where `LABEL` is the server's `label` value (default `openrunner`). For a matrix `runs-on: ${{ matrix.os }}`, change only the Linux values. Leave Windows and macOS jobs as the user decided. When the repository has runners of more than one system, add the label of the system (`Linux`, `macOS` or `Windows`), because `[self-hosted, LABEL]` alone matches all of them.
- Keep every pinned action reference as it is.

Container mode:

- When the effective server mode stays `auto`, add `container: IMAGE` to every moved job, because without it an `auto` server runs the job on the host. Use the server's `default_image` unless the user names another image. When the server mode is `container`, the key is not needed.
- When the image lacks commands that an OpenRunner job image has (facts 30), propose that image, the one of the language of the job or else `full`: as `container:` for the job, or as `default_image` of the server when the user agrees, because that holds for every registration.
- Otherwise add an install step before the first use of each command that the image lacks, for example `sudo apt-get update && sudo apt-get install -y gh upx-ucl`. Check the package names with the throwaway-container install in `references/server.md`, section 3, before you write them.
- Rewrite each workspace bind mount (facts 19). `docker build` with the workspace as context works unchanged; for a container that needs files from the workspace, use `docker create` plus `docker cp`. When the right rewrite is not clear from the workflow, ask the user.
- Report the tests that skip or fail as root. Changing them is not part of the move unless the user asks.

Host mode:

- Remove `sudo`. Replace a package install with a setup action (`actions/setup-go`, `actions/setup-node` and similar) or with a download of a pinned release into `$RUNNER_TEMP` with a checksum check. When neither exists for a tool, that job cannot run in host mode: report it.
- A job with `container:`, `services:` or a Docker action cannot run in host mode (facts 14): keep it on a GitHub-hosted runner if the user agreed, else report it.

Then:

1. Update the project's agent instruction file (`AGENTS.md`, or the file the project uses) and any README section that names the runner: the runner labels, the mode, the image, the number of registrations, and the facts a contributor needs (for example "jobs run as root in container mode, so permission tests skip").
2. Check every changed workflow with `actionlint FILES` when `command -v actionlint` finds it. actionlint rejects a custom runner label such as `openrunner` with a `[runner-label]` error until `.github/actionlint.yaml` lists it under `self-hosted-runner: labels:`, so add that file (or the label to an existing one) in the same commit. Without it, read each changed file again; the run of Step 7 then catches a syntax error, because GitHub fails such a run with "Invalid workflow file" and the line number.
3. Commit the workflow change in its own commit through the project's commit workflow. Do not push yet: the runner must exist before the first job is queued.

## Step 6: Change the server

With SSH, ask once with AskUserQuestion and list every change: the config lines (with the backup file name), each new registration name, the fork protection entry, and how the change is applied: a reload, or for a version before 1.1.0 the update or the restart with its idle condition. After the approval, follow `references/server.md` in this order:

1. Back up and edit `config.toml` (section 5). Skip it when nothing in the file needs to change.
2. Register each new registration (section 6).
3. Apply the change as section 7 says for the version of the server. From 1.1.0 on this is `openrunner reload`, without a restart and without an idle check (facts 2).
4. Verify: `active`, a "Listening for Jobs" line for each new registration (after an update or a restart, for each registration of the server), and every registration of this repository `online` on GitHub. On failure, restore the backup as section 7 shows and report.

Without SSH, put the same commands into the report as a numbered list, with `OWNER/REPO`, the registration names and the config lines filled in. The registration command keeps the `gh api ... | ssh ...` form so the token never appears on a screen.

Through the GitHub App of the server (version 1.5.0 or later, facts 33), no command runs on the server:

1. Give the user the address `https://github.com/settings/installations` and ask them to open **Configure** next to the App of the server (its name starts with `openrunner-`) and to add this repository to the chosen repositories. With "All repositories" there is nothing to do.
2. Wait for the runner with a bounded loop of at most 7 minutes, because the server reads the choice every 5 minutes: repeat the `gh api repos/OWNER/REPO/actions/runners` call of Step 3 every 20 seconds until a runner with the label of the server is `online`. When none appears, say so and name what to check on the server: `openrunner status` shows the App and its last read, and the service log names the reason.
3. The server adds one registration for the repository, with the name `<server>-<repository>`. More registrations for parallel jobs, the values of a `[registrations.<name>]` section and, for a public repository, the entry in `fork_pull_requests_disabled` (facts 12) are still changes on the server: make them over SSH with the approval above, or put them into the report as commands (`openrunner set`, or the Settings page of the web interface).

## Step 7: Verify with a real run

1. Push the commit, or start a `workflow_dispatch` workflow with `gh workflow run`. When a workflow runs only on `release`, say it was not run; do not create a release only to test.
2. Watch the run. Print each job's conclusion as it lands. On the first job that is neither `success` nor `skipped`, print its name and the full output of `gh run view RUN --log-failed`, and stop to report. Do not cut the log with `tail`, because the cause is often above the last lines. Use a bounded background loop, not a bare `gh run watch`.
3. Prove the mode from the step list of one moved job (facts 15): `gh run view RUN --json jobs --jq '.jobs[] | select(.name == "JOB") | .steps[].name'`. Name the job, because the first job of the run can be one that stayed on a GitHub-hosted runner. "Initialize containers" present means container mode; absent means host mode.
4. With more than one registration, check that jobs ran at the same time: compare the `startedAt` and `completedAt` values of the matrix jobs (`gh run view RUN --json jobs --jq '.jobs[] | {name, startedAt, completedAt}'`).

## Final report

In this order:

1. What changed in the project: files and commit.
2. What changed on the server: backup file, config lines, registration names, and how the change was applied (reload, update or restart, with the time). Or, without SSH, the command list.
3. Verification: the run URL, each job's conclusion, the mode proven from the step list, and whether jobs ran in parallel.
4. What was not verified and why (for example a release-only workflow).
5. What remains: jobs still on GitHub-hosted runners, tests that skip as root, the decisions the user still has to make.
