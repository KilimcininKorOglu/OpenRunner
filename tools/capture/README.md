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

## Checks

```sh
uv sync
uv run python -m unittest discover -s tests -t .
uv run ruff format --check .
uv run ruff check .
lizard -C 10 -w --exclude './.venv/*' .
```
