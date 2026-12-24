# Job Images

OpenRunner publishes images for jobs that run in a container. They hold the tools that workflows use most, so a job does not install them again. All images are tags of one package, for `x64` and `arm64`:

```text
ghcr.io/kilimcininkoroglu/openrunner-job
```

## Tags

| Tag      | Use it for                          | Main tools                                                                                                                                                           |
|----------|-------------------------------------|----------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `full`   | Every job that needs no small image | Compilers, `cmake`, `ninja`, Node.js, `npm`, `yarn`, Python, Docker CLI, `gh`, `upx`, `rsync`, `shellcheck`, `sqlite3`, `psql`, `mysql`, `minisign`, `jq`, `yq`      |
| `go`     | Go                                  | Go                                                                                                                                                                   |
| `rust`   | Rust                                | `rustup`, stable Rust, `clippy`, `rustfmt`, `gcc`, `musl-gcc`                                                                                                        |
| `node`   | Node.js                             | Node.js LTS, `npm`, `yarn`, `pnpm`                                                                                                                                   |
| `python` | Python                              | Python, `pip`, `pipx`, `uv`, `gcc`                                                                                                                                   |
| `php`    | PHP                                 | PHP, `composer` and the extensions `bcmath`, `curl`, `gd`, `intl`, `mbstring`, `mysqli`, `pdo_mysql`, `pdo_pgsql`, `pdo_sqlite`, `pgsql`, `sqlite3`, `xml` and `zip` |
| `java`   | Java and Kotlin                     | JDK LTS, `mvn`, `gradle`                                                                                                                                             |
| `dotnet` | .NET                                | .NET SDK LTS                                                                                                                                                         |
| `swift`  | Swift programs for Linux            | Swift with its package manager                                                                                                                                       |

The `java` image has no Android SDK. Apps for iOS and macOS need Xcode, so build them in a host job on a Mac and not in the `swift` image.

Every image is based on Ubuntu 24.04, runs as `root` and has `bash`, `git`, `curl`, `jq`, `make`, `sudo`, `ssh`, `gh`, `upx`, `rsync`, `tar`, `zstd`, `xz`, `zip` and `unzip`. Install other packages with `apt-get update` and `apt-get install`. For another version of a language, use the action for it, for example `actions/setup-go`.

`full` is `default_image`: a job in a container that names no image runs in it. The first job that needs it downloads it, or the start of the service when it repairs the [owner of the tool cache](execution-modes.md#tool-cache-owner).

## Use an Image

For one job, name the image in the workflow:

```yaml
jobs:
  test:
    runs-on: [self-hosted, openrunner]
    container: ghcr.io/kilimcininkoroglu/openrunner-job:go
    steps:
      - uses: actions/checkout@v7
      - run: go test ./...
```

For every job in a container that names no image, set `default_image`:

```sh
openrunner set default_image ghcr.io/kilimcininkoroglu/openrunner-job:full
```

## Fixed Versions

The tags above move. The images are built again each week to get the security updates of the packages, and every job pulls its image, so the next job uses the new build. A server that has the image downloads only the updated packages. When the version of a tool changes, it downloads the image again, except for the parts that stayed the same. While there is no newer build, a job downloads nothing. A build that fails its checks moves no tag.

Each build also gets a tag that never moves, the name with the date and a number, for example `go-20270104-12`. Use it when a job must not change by itself. The [package page](https://github.com/KilimcininKorOglu/OpenRunner/pkgs/container/openrunner-job) lists these tags.
