# Capture tools

These tools turn recorded runner traffic into the public protocol fixtures in `tests/fixtures/protocol/`. Each fixture holds one request and its response. Every value that is not a protocol word is replaced, and a leak check proves that no recorded value reached a public file.

## Rules

- Raw captures hold live tokens and account data. Keep them in a private directory outside every git working tree, with mode 700 for the directory and 600 for the files.
- Keep the salt file private. It makes the fake values repeatable across runs; anyone who has it can test guesses against the fake values.
- Run the leak check on every file you commit. A commit is allowed only when it exits with status 0.
- Add a value to `leak-allow.txt` only after you check by hand that it is public: a protocol word, a public version, or synthetic text from the capture workflows.

## Steps

1. Record the official runner behind mitmproxy to a flows file, and record github-act-runner with `--trace` to log files.
2. Export the flows to raw JSON Lines. The addon runs inside mitmdump:

   ```sh
   mitmdump -n -q -r FLOWS -s export_mitm.py --set export_path=RAW/official.jsonl --set export_client=official
   ```

3. Parse the github-act-runner logs:

   ```sh
   uv run python parse_gar.py RAW/github-act-runner.jsonl TRACE.log [TRACE.log ...]
   ```

4. Create the salt once:

   ```sh
   openssl rand -out SALT -hex 32 && chmod 600 SALT
   ```

5. Scrub one client per run. `COMMIT` is the commit of the client source that made the traffic; every fixture records it in `source.commit`.

   ```sh
   uv run python scrub.py SALT ../../tests/fixtures/protocol official=COMMIT RAW/official.jsonl
   uv run python scrub.py SALT ../../tests/fixtures/protocol github-act-runner=COMMIT RAW/github-act-runner.jsonl
   ```

   `scrub.py` writes every fixture name it makes, so a later capture of the same client would replace the fixtures of the first one. Scrub a later capture to a temporary directory and copy only the new names.

6. Run the leak check. Pass account names, user names and other known private text with `--term`:

   ```sh
   uv run python leakcheck.py --raw RAW/official.jsonl --raw RAW/github-act-runner.jsonl \
     --term ACCOUNT --allow leak-allow.txt ../../tests/fixtures/protocol FILES...
   ```

   The check prints the file and the kind of each value it finds, never the value itself.

## Docker API recording

`tests/fixtures/docker/` holds the Docker API requests that the docker CLI sends for the runner's job container commands, and the daemon's answers. The commands, their order and their arguments come from the runner source (`ContainerOperationProvider.cs`, `DockerCommandManager.cs`, `StepHost.cs`). Every name, label and path in them is synthetic.

1. Copy `docker_record.py` and `docker_sequence.sh` to a test machine that has Docker and the system Python, and run the sequence. The directory must not exist:

   ```sh
   sh docker_sequence.sh /tmp/openrunner-dockerrec
   ```

   `docker_record.py` relays a Unix socket to `/var/run/docker.sock` and writes every byte to `recording.jsonl`. The sequence points `DOCKER_HOST` at that socket, so the recording holds only the docker CLI's own traffic.

2. Copy the directory to this machine and write the fixtures:

   ```sh
   uv run python docker_parse.py DIRECTORY ../../tests/fixtures/docker
   ```

   `exchanges.jsonl` holds one HTTP exchange per line, in the order the client sent the requests. `commands.jsonl` holds one docker command per line with its output and exit code.

3. Run the leak check on both files.

## Image reference recording

`tests/fixtures/docker/references.jsonl` holds how the docker CLI reads an image reference in `docker pull` (the runner's `DockerPull`, `DockerCommandManager.cs:96-100`). `docker_refprobe.py` runs `docker pull` for each case against a stand-in daemon on a Unix socket. The daemon answers the version ping, records every request and answers the pull with an empty stream, so no registry is contacted. The cases come from the test tables of distribution/reference and go-digest, and from casing, length, digest and whitespace edges.

1. On a test machine with the docker CLI and the system Python (the file must not exist):

   ```sh
   python3 docker_refprobe.py /tmp/openrunner-refprobe.jsonl
   ```

2. Copy the file to `tests/fixtures/docker/references.jsonl` and run the leak check on it.

The first line holds the client version, API version and Go version. Every other line holds the reference, the CLI's stdout, stderr and exit code, and the requests the CLI sent.

## Pull stream recording

`tests/fixtures/docker/pull-streams.jsonl` holds what `docker pull` prints for the engine's answer to the image pull. `docker_pullprobe.py` uses the stand-in daemon of `docker_refprobe.py` and answers the pull of `busybox:1` with a crafted status and body for each case. The cases cover the display rules of the CLI's jsonmessage package (progress, id, stream, status, aux, errorDetail), the JSON reading of the message fields (key casing, null, repeated keys, wrong types, invalid UTF-8, surrogates), the stream framing and syntax errors, how the error texts quote characters and escape sequences, and error answers of the engine.

1. On a test machine with the docker CLI and the system Python, from this directory or with this directory on the path (the file must not exist):

   ```sh
   python3 docker_pullprobe.py /tmp/openrunner-pullprobe.jsonl
   ```

2. Copy the file to `tests/fixtures/docker/pull-streams.jsonl` and run the leak check on it.

The first line holds the client version, API version and Go version. Every other line holds the case name, the answer status, the answer body in base64, and the CLI's stdout, stderr and exit code. The stderr of an engine answer with an empty body names the temporary socket path, so it differs between runs.

## Engine answer recording

`tests/fixtures/docker/engine-answers.jsonl` holds what the docker CLI prints for engine error answers and which API version path it uses for each version the engine names in its ping answer. `docker_errprobe.py` extends the stand-in daemon of `docker_refprobe.py`: it answers the pull of `busybox:1` with a crafted status, content type and body (JSON errors, wrong field types, key casing, nesting at and past the depth limit, content types other than `application/json`, empty bodies, a 1 MiB body, unknown status codes), and answers the ping with a crafted status and `Api-Version` header. It then points the CLI at engine addresses that cannot be reached: a missing socket, a socket nobody listens on, a regular file, a socket without permissions and a path through a regular file.

1. On a test machine with the docker CLI and the system Python, from this directory or with this directory on the path (the file must not exist):

   ```sh
   python3 docker_errprobe.py /tmp/openrunner-errprobe.jsonl
   ```

2. Copy the file to `tests/fixtures/docker/engine-answers.jsonl` and run the leak check on it.

The first line holds the client version, API version and Go version, and the temporary socket path the error texts name. An error line holds the case name, the status, the content type, the body unit in base64 and how many times it repeats, and the CLI's stdout and stderr in base64 and exit code. A version line holds the case name, the ping status, the `Api-Version` header (null when absent), the CLI's stdout, stderr and exit code, and the requests the CLI sent. A connection line holds the case name, the engine address, the user id the probe ran as (the permission case needs a user other than root), and the CLI's stdout and stderr in base64 and exit code.

## Command answer recording

`tests/fixtures/docker/command-answers.jsonl` holds what the runner's docker commands (`version`, `ps`, `network prune`, `network create`, `network rm`, `rm`, `start`, `inspect`, `create`, `logs`, `exec`) print and which requests they send for engine answers the recorded engine did not give: listings with entries, empty and null listings, warnings, a container created after a missing image, a container that is already started, objects that do not exist, error answers, bodies that are not JSON, success bodies of the wrong shape for each command (another root type, an empty or blank body, a body cut inside or after its first value, trailing bytes, a field of another type, also among the fields the command does not print, keys in another case and repeated keys), an engine that names an older API version, a network marked as ingress, image references without a tag or with a digest or as an id, and repeated or bare `-e` options. For `create` it also records values with characters a JSON encoder may escape in `-e`, `--workdir` and `-v`, an engine that names an older API version, an invalid image reference, a digest in place of a name, and the image name the CLI prints for a missing image in several reference forms. For `logs` it records multiplexed streams with a stdin frame, an empty frame, a system error frame, an unknown stream type, a header or frame cut by the end of the answer, non-zero padding bytes and binary output, an inspect answer that names another id, and inspect answers without `Config`, with an empty, blank or slashed id, or with fields of another type. For `exec` it records the switch to a raw stream (the stand-in waits up to ten seconds for the client to close its side and records what the client wrote), the same streams as for `logs`, a stream sent in the same write as the switch, exec ids that are empty, blank, padded, slashed, of another type or missing, start answers that do not switch, exit codes past 255, negative, past the integer range, of another type or null, failed exec inspects, exec create and exec inspect bodies of another root type or empty, a later `ExitCode` key with `null` or another value, a dummy inspect answer that is not JSON, empty or repeated `-e` names, and the runner's release check without options. `docker_cmdprobe.py` extends the stand-in daemon of `docker_refprobe.py`: each case scripts the answers per request line (method and path without the version prefix), in the order they are given, the last one repeated; a request line without a script gets a 404 with `page not found`, and the version request gets a fixed server version when the case does not script it. The commands get the arguments the runner passes, with the runner's quoting undone as its process start undoes it.

1. On a test machine with the docker CLI and the system Python, from this directory or with this directory on the path (the file must not exist):

   ```sh
   python3 docker_cmdprobe.py /tmp/openrunner-cmdprobe.jsonl
   ```

2. Copy the file to `tests/fixtures/docker/command-answers.jsonl` and run the leak check on it.

The first line holds the client version, API version and Go version, the temporary socket path, and the variable the CLI process has in its environment (a bare `-e NAME` takes the CLI's own value). A case line holds the case name, the CLI arguments, the API version the engine names in its answers, the scripted answers (status, content type, body in base64), the requests the CLI sent (method, path, query, content type, body in base64, and the answer it got) and the CLI's stdout and stderr in base64 and exit code. The order of `Env` in the container create body changes from run to run for the same arguments.

## Checks

```sh
uv sync
uv run python -m unittest discover -s tests -t .
uv run ruff format --check .
uv run ruff check .
lizard -C 10 -w --exclude './.venv/*' .
```
