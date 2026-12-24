# Registrations Through a GitHub App

A server can add its registrations itself. You connect the server once with a GitHub App of its own in your GitHub account. After that you choose the repositories on GitHub, and the server adds a registration for each one. You type no token on the server.

Registrations that you add with a token work as before, next to the ones of the App.

## How It Works

1. **Connect**: The server asks GitHub to create a private GitHub App in your account. You confirm it in the browser. The App belongs to this one server.
2. **Choose the repositories**: On GitHub, you install the App on your account and choose all repositories or some of them.
3. **The server adds the registrations**: The service reads every 5 minutes which repositories the App may see. It adds a registration for each repository that has none on this server.
4. **Use it**: A job with `runs-on: [self-hosted, openrunner]` in such a repository runs on this server.

The first read comes 20 seconds after the start of the service. A new repository gets its registration 5 minutes after you choose it, at the latest.

## Connecting the Server

Connect a server once. Use one of these three ways.

- **Web interface**: Open the **Registrations** page and select **Connect to GitHub**. GitHub sends the browser back to the page when the App is created.
- **Command line**: Run [`openrunner app connect`](cli.md#openrunner-app-connect) on the server and open the address that it prints.
- **MCP**: The tool `connect_github_app` gives an address. Open it in a browser that reaches the service under the same address as the AI client.

The address of the command and of the tool is good for one hour and for one use.

When the App is connected, the server shows the address where you choose its repositories. You can change the choice later on GitHub: **Settings**, **Applications**, **Installed GitHub Apps**, and then **Configure** next to the App.

## What the Server Does with Your Choice

| You do this on GitHub                 | The server does this                                                               |
|---------------------------------------|------------------------------------------------------------------------------------|
| Choose a repository                   | Adds a registration with the name `<server>-<repository>`                          |
| Choose a repository that has one here | Nothing; the registration that you added stays the only one                        |
| Take a repository out of the choice   | Removes the registration that it added for it; a job that runs there ends normally |
| Uninstall the App from your account   | Removes every registration that it added                                           |

- **Your own registrations**: The server never removes or changes a registration that you added with a token.
- **Settings of a registration**: A registration of the App takes the settings of `config.toml` like every other one. You can give it values of its own in a `[registrations.<name>]` section and put it in `fork_pull_requests_disabled`. These values stay when the server removes the registration, so the registration has them again when you choose the repository again.
- **The row on GitHub**: After you take a repository out of the choice, the App can no longer reach it. The runner list of that repository keeps the row of the server as offline. Delete the row there, or leave it: when you choose the repository again, the server takes the same row over.
- **A registration that you remove yourself**: While its repository is still chosen, the server adds it again at the next read. Take the repository out of the choice on GitHub first.
- **One connection per repository**: Each registration holds one open connection to GitHub and runs one job at a time. With "All repositories", the server adds a registration for every repository of the account.

## Turning the Automatic Registrations Off

The setting `github_app_sync` is on by default. With `github_app_sync = false` the server adds and removes no registration by itself. The App stays connected, and the registrations that are there keep running.

```sh
sudo -u openrunner openrunner set github_app_sync false
```

The change needs no restart. See [Configuration](configuration.md#global-settings).

## What the Server Keeps

| File                                       | Content                                                           |
|--------------------------------------------|-------------------------------------------------------------------|
| `<data_dir>/github-app.json`               | The ID of the App and its private key (mode `0600`)               |
| `<data_dir>/github-app-registrations.json` | The registrations that the server added for the App (mode `0600`) |

The private key stays on the server. With it, the server can add and remove self-hosted runners in the repositories that you chose, and it can do nothing in a repository that you did not choose. The App has the permission "Administration: read and write" for these repositories, because GitHub asks for it to register a runner. Keep `<data_dir>` readable only by the service account.

To take the access away, uninstall the App on GitHub or delete it there (**Settings**, **Developer settings**, **GitHub Apps**).

## When Something Goes Wrong

- **The repositories were not read**: The service log has the line `The repositories of the GitHub App were not read` with the reason, once for each reason. The **Registrations** page and [`openrunner status`](cli.md#openrunner-status) show the last read. A read that fails changes no registration.
- **No registration is added**: The service adds no registration for the App while it cannot read one of the registrations on the server, or while a directory of a removed registration still holds other files. The service log names that registration. Repair or delete it, and the next read goes on.
- **The name is taken on GitHub**: When another runner of the repository already has the name `<server>-<repository>`, the server adds no registration and writes the reason to the service log once. Remove that runner on GitHub, or add the registration yourself under another name.
- **An operation is running**: The web interface and MCP start no other operation while the service adds or removes a registration for the App. Try again a few seconds later.
