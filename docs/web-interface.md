# Web Interface and MCP

The running service can serve a web interface and an MCP server. Both are off by default, and both do the same things:

- show the state of each registration
- show the running and the ended jobs, with the log of each step and the step summaries
- cancel a running job
- change the settings of `config.toml`
- add and remove registrations
- install a new version of OpenRunner
- restart the service

The web interface is for a browser. The MCP server is for an AI client, for example Claude Code. They share one address and port, and each one has its own secret. You can use one without the other.

!!! warning "Whoever signs in controls the runner"
    A person with the login or the MCP token can change where jobs run and can register other repositories. Protect both like an administrator password of the server.

## Turning On the Web Interface

1. Make the hash of your password. The command asks for the password twice and prints one line. The password needs at least 15 characters.

    === "Linux (`systemd`)"

        ```sh
        sudo -u openrunner openrunner web-password
        ```

    === "macOS (`LaunchAgent`)"

        ```sh
        OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml" "$HOME/.local/bin/openrunner" web-password
        ```

    === "Windows"

        ```powershell
        openrunner web-password
        ```

2. Add these lines to `config.toml`, with the line from step 1 as the last one. Put them above the first `[registrations.<name>]` section, because TOML counts every line below a section header as part of that section.

    ```toml
    web_listen = "127.0.0.1:8090"
    web_admin_user = "admin"
    web_admin_password_hash = "pbkdf2-sha256:600000:<salt>:<hash>"
    ```

3. Restart the service once when no job runs, because `web_listen` is read only at the start:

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

The service log then shows the address of the web interface. When `web_listen` is set and there is neither a login nor an MCP token, the service does not start.

There is one user. To change the username or the password, edit `config.toml`. The service takes the change without a restart and ends every open session. The web interface and the MCP server never show these values and cannot change them.

## Opening the Web Interface

`web_listen` takes only a loopback address such as `127.0.0.1` or `[::1]`, so other machines cannot reach the port. There are two ways to open the page from another machine.

### Through an SSH Tunnel

```sh
ssh -L 8090:127.0.0.1:8090 <user>@<server>
```

Keep the tunnel open and go to `http://127.0.0.1:8090`. Use the same port number on both sides, because the service refuses requests for another port.

Safari does not keep the session at an address without HTTPS. Use Chrome or Firefox for the tunnel, or a reverse proxy with HTTPS.

### Through a Reverse Proxy with HTTPS

Put a reverse proxy on the same machine and set its address in `config.toml`:

```toml
web_url = "https://runner.example.com"
```

`web_url` is an `https://` address without a path. The service answers only requests whose `Host` header is the host of `web_url` or its own loopback address. Caddy sends the first one and nginx the second one by default, so neither needs a setting for it.

=== "Caddy"

    ```text
    runner.example.com {
        reverse_proxy 127.0.0.1:8090
    }
    ```

=== "nginx"

    ```nginx
    location / {
        proxy_pass http://127.0.0.1:8090;
    }
    ```

## Using the Web Interface

The language follows your browser and the theme follows your system. You can change both in the menu.

| Page              | What you do there                                                                                                                  |
|-------------------|------------------------------------------------------------------------------------------------------------------------------------|
| **Status**        | See the version, each registration with its connection to GitHub, and the latest jobs                                              |
| **Jobs**          | Open a job to see its steps, logs and summaries, follow a running step live, or cancel the job                                     |
| **Registrations** | Add a repository, an organization, or an enterprise, or remove one; connect the server with a [GitHub App](github-app.md)          |
| **Settings**      | Change the settings of `config.toml`; the page says when each setting is used and locks the ones that an environment variable sets |
| **System**        | Install a new version or restart the service                                                                                       |

- **Sessions**: A session ends 7 days after its last use. A restart of the service also ends it.
- **Starting**: After a start, a registration shows as starting while the service cleans up. It takes no job until then. See [Startup Crash Cleanup](observability-and-maintenance.md#startup-crash-cleanup).
- **Waiting**: While a [limit for new jobs](configuration.md#limiting-the-jobs-of-the-server) is reached, the **Status** page names the reason and shows each idle registration as waiting. GitHub can show such a registration as offline.
- **Jobs**: The page shows the jobs that this service ran while the web interface or the MCP server was on. See [Job History](observability-and-maintenance.md#job-history).
- **Registrations**: You type a registration token, a removal token, or a personal access token (PAT) each time. The service uses it for that one step and does not save it. Removing a registration here also deletes its own values from `config.toml`. `openrunner remove` leaves them in the file.
- **Settings**: A saved change keeps the comments of the file. If the service could not start with a change, it refuses the change and leaves the file as it is.
- **Restart and update**: The service takes no new job, waits for the running jobs, and then restarts. See [Updating from the Web Interface](updating-and-troubleshooting.md#updating-from-the-web-interface).

### The Settings Page Is Read-Only

The service needs write access to the directory of `config.toml`. On Linux, an installation from before the web interface does not give it. Run the new `deploy/install.sh` once, then restart the service with `sudo systemctl restart openrunner` when no job runs. `openrunner update` does not change the `systemd` unit.

## Turning On the MCP Server

1. Make a token. The command shows the token once and prints the line for `config.toml` with its hash:

    === "Linux (`systemd`)"

        ```sh
        sudo -u openrunner openrunner mcp-token
        ```

    === "macOS (`LaunchAgent`)"

        ```sh
        OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml" "$HOME/.local/bin/openrunner" mcp-token
        ```

    === "Windows"

        ```powershell
        openrunner mcp-token
        ```

2. Add the line to `config.toml`, above the first `[registrations.<name>]` section:

    ```toml
    web_listen = "127.0.0.1:8090"
    mcp_token_hash = "sha256:<hash>"
    ```

3. If `web_listen` is new, restart the service once. A running service with `web_listen` takes the token without a restart.

The address is `<address of the web interface>/mcp`, for example `http://127.0.0.1:8090/mcp` or `https://runner.example.com/mcp`. The [SSH tunnel and the reverse proxy](#opening-the-web-interface) work for it in the same way.

To replace a lost token, make a new one and change the line. The old token stops working as soon as the service reads the file.

### Connecting a Client

The server speaks Streamable HTTP with the protocol revision `2026-07-28`. A client that knows only older revisions gets an error that names this revision. The client sends the token in the `Authorization` header.

Claude Code:

```sh
claude mcp add --transport http openrunner http://127.0.0.1:8090/mcp --header "Authorization: Bearer <token>"
```

Clients with a JSON configuration often take this form:

```json
{
  "mcpServers": {
    "openrunner": {
      "type": "http",
      "url": "http://127.0.0.1:8090/mcp",
      "headers": { "Authorization": "Bearer <token>" }
    }
  }
}
```

### Tools

| Tool                  | Changes something | What it does                                                                                        |
|-----------------------|-------------------|-----------------------------------------------------------------------------------------------------|
| `get_status`          | No                | Shows the version, a newer version, each registration, and why no new job is taken                  |
| `list_jobs`           | No                | Lists the jobs in the history, 25 on a page                                                         |
| `get_job`             | No                | Shows a job with its steps and errors                                                               |
| `get_step_log`        | No                | Reads the log of a step in parts of at most 32 KiB                                                  |
| `get_step_summary`    | No                | Reads the summary of a step in parts of at most 32 KiB                                              |
| `cancel_job`          | Yes               | Cancels a running job                                                                               |
| `get_settings`        | No                | Shows the settings and when a change of each one is used                                            |
| `change_settings`     | Yes               | Changes settings in `config.toml`                                                                   |
| `add_registration`    | Yes               | Adds a repository, an organization, or an enterprise                                                |
| `connect_github_app`  | Yes               | Gives the address of a page that connects the service with a [GitHub App](github-app.md) of its own |
| `remove_registration` | Yes               | Removes a registration and its own values in `config.toml`                                          |
| `install_update`      | Yes               | Installs the newer version that `get_status` shows                                                  |
| `get_operation`       | No                | Shows the result of the last added or removed registration or installed version                     |
| `restart_service`     | Yes               | Restarts the service after its running jobs                                                         |

### Before You Give an AI Client Access

- **GitHub tokens reach the AI provider.** To add or remove a registration, you give the GitHub token to the client. The token then goes to the provider of the AI model and stays in the conversation. Use the registration token or the removal token, because it is valid for only one hour. A PAT stays valid until it expires or you revoke it. To use a PAT, add the registration in the web interface instead.
- **Jobs write text that the AI reads.** Job names, logs, and summaries come from workflows. A pull request can put instructions for the AI into them. Let the client ask you before it uses a tool that changes something.
