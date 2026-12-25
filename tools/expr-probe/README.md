# Expression and masking probe

The probe runs cases through the `Sdk` library of actions/runner and writes the real results as fixtures:

- expressions (`src/Sdk/DTExpressions2`) to `tests/fixtures/expressions/`; the `openrunner-expr` tests compare every result with OpenRunner;
- the step templates of a job message (`PipelineTemplateEvaluator` of `src/Sdk/DTPipelines`, with the workflow schema) to `tests/fixtures/expressions/`;
- secret masking (`src/Sdk/DTLogging/Logging`: `SecretMasker`, `ValueEncoders`) to `tests/fixtures/masking/`;
- the step log upload of `ResultsHttpClient` (`src/Sdk/WebApi/WebApi`) without the Azure SDK to `tests/fixtures/blob/`;
- the live console feed message (`TimelineRecordFeedLinesWrapper`, `src/Sdk/DTWebApi/WebApi`) to `tests/fixtures/feed/`;
- the `string.ToLowerInvariant` of each Unicode scalar value, which the runner applies to the `.runner` text before it hashes the container label (`IOUtil.GetSha256Hash`), to `tests/fixtures/unicode/`;
- the lines the runner reads from a step process's output (`ProcessInvoker.StartReadStream` over a real child process) to `tests/fixtures/output/`;
- the docker path the runner finds in PATH (`WhichUtil.Which` of `src/Runner.Sdk/Util`, the Linux branch) to `tests/fixtures/docker/`, and the path of any program on Windows to `tests/fixtures/which/`;
- the event payload file the runner writes before each step (`ExecutionContext.WriteWebhookPayload` with `GetGitHubContext`, over the context data of `src/Sdk/DTPipelines`) to `tests/fixtures/event/`;
- composite string formatting (`string.Format(CultureInfo.InvariantCulture, ...)` for script formats and dynamic display names) to `tests/fixtures/format/`.

The actions/runner commit is in `.github/upstream-runner.sha`.

## Files

- `MaskProbe.cs`: the masking modes (`encode`, `mask`, `words`, `class`, `ampersand`, `search-corpus`).
- `UploadProbe.cs`: the `upload` mode. It gives `ResultsHttpClient` a local HTTP handler that records each request and answers it, so nothing leaves the process.
- `FeedProbe.cs`: the `feed` mode. It keeps each line as `JobServerQueue.QueueWebConsoleLine` does, serializes the message as `StringUtil.ConvertToJson` does and splits its UTF-8 bytes into the 1024-byte websocket fragments of `ResultServer.AppendLiveConsoleFeedAsync`. Those two runner classes are outside the Sdk project, so the probe copies their few lines and cites them.
- `OutputProbe.cs`: the `output` mode. For each case it starts `/bin/sh`, which writes each write of the case with `cat` and pauses between writes, once to stdout and once to stderr. It reads the stream with the process settings of `ProcessInvoker.ExecuteAsync` when the step host gives no output encoding, and with a copy of the `StartReadStream` loop.
- `WhichProbe.cs`: the `which` mode. For each case it builds a file tree in a new temporary directory, sets PATH, the case's variables and the current directory, and calls `WhichUtil.Which("docker", require: true)` as `DockerCommandManager` does. `WhichUtil.cs` and the files it needs (`ArgUtil`, `PathUtil`, `IOUtil`, `StringUtil`, `ITraceWriter`) are compiled in unchanged, without `OS_WINDOWS`.
- `TemplateProbe.cs`: the `template` mode. It evaluates each case with the runner's `PipelineTemplateEvaluator` as `ExecutionContext.ToPipelineTemplateEvaluator` builds it (workflow schema, no truncated error messages) and with the functions `StepsRunner.cs` registers. It also searches for limits: the least memory limit a case passes with, and the most items a built token passes with. The `template-trace` mode evaluates the same cases, except those that search for a limit, with a trace writer and prints the debug lines, formatted as `ConditionTraceWriter` does for `if` and as the template trace writer of `ExecutionContext` does for the other methods.
- `EventProbe.cs`: the `event` mode. It reads each case's github context with the runner's `JsonUtility`, then writes the event payload file with copies of `WriteWebhookPayload` and `GetGitHubContext` (`Runner.Worker/ExecutionContext.cs`, outside the Sdk project; the probe cites them), and reads the file's bytes back.
- `FormatProbe.cs`: the `format` mode. It parses each JSON line (`name`, `format`, `args`) and writes either the `string.Format(CultureInfo.InvariantCulture, ...)` `output` string or the exception `error`.
- `Program.cs`: picks the mode. Without a mode name it reads a context and a case file and prints one JSON line per case. The `trace` mode prints the lines the evaluator writes to its trace for each case. The `lower` mode prints each Unicode scalar value that `ToLowerInvariant` changes. `ContextValue` and `Status` are ports of the runner's `ContextValueNode` and status functions; each cites its source file.
- `Probe.csproj`: the .NET project. Its assembly name is `Test`, because the Sdk project gives `InternalsVisibleTo("Test")` and `ParseException.Kind` is internal. It targets the .NET release of the runner.
- `run.sh`: builds the probe in the .NET SDK container that the script names by digest, and writes the result files.

## Inputs and results

In `tests/fixtures/expressions/`:

| Cases                  | Context                                 | Memory limit                | Results                  | Trace lines             |
|------------------------|-----------------------------------------|-----------------------------|--------------------------|-------------------------|
| `cases.tsv`            | `context.json`                          | default (1 MiB)             | `results.jsonl`          | `traces.jsonl`          |
| `memory-cases.tsv`     | `context.json`                          | 100 bytes                   | `memory-results.jsonl`   | `memory-traces.jsonl`   |
| `typed-cases.tsv`      | `context.typed.json` (job message form) | default                     | `typed-results.jsonl`    | `typed-traces.jsonl`    |
| `tokens.tsv`           | none                                    | none                        | `tokens-results.jsonl`   | none                    |
| `template-cases.jsonl` | `template-context.json`                 | 10 MiB, or the case's `max` | `template-results.jsonl` | `template-traces.jsonl` |

A trace row of a template case has `changed` when the trace writer itself failed and so changed the result: it holds the message of the changed result.

A case line is `<job status>\t<expression as a JSON string>`. A token line is `<template or context>\t<JSON>`; the probe reads it with the runner's `JsonUtility`, and a template result shows the token's file, line and column when one is set.

A template case holds a name, the evaluator method (`env`, `if`, `with`, `name`, `continue`, `defaults`), the token in job message form, and optionally the job status, the file table (`files`), the memory limit (`max`), `"functions": "none"` for a job-level evaluation that registers no function, and `"search": "max"` for the least memory limit the case passes with. A result holds the value, or the exception type, its message and the validation errors. `TemplateProbe.cs` also builds deep and large tokens (`generated` and `search` lines). Long cases are not stored: `Generated()` in `Program.cs` builds them, and the Rust test builds the same text from the case name.

The typed cases run in order on one context object, so a dictionary keeps the lookup index that its first lookup built.

In `tests/fixtures/masking/` (`MaskProbe.cs`):

| Input                  | Results                                        | What it holds                                                                                                                                                                   |
|------------------------|------------------------------------------------|---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `encode-values.jsonl`  | `encode-results.jsonl`                         | each value through the eleven value encoders the runner adds (`HostContext.cs`)                                                                                                 |
| `cases.jsonl`          | `results.jsonl`                                | masked text for secret variables, regex hints, values and `add-mask` data, added as `Worker.cs` and `ActionCommandManager.cs` add them; `error` when the runner refuses a regex |
| none                   | `word-characters.txt`                          | the UTF-16 code units the .NET regex engine counts as word characters for `\b`                                                                                                  |
| none                   | `digit-characters.txt`, `space-characters.txt` | the UTF-16 code units the .NET regex engine's `\d` and `\s` match on their own                                                                                                  |
| none                   | `ampersand-search.txt`                         | code points that change the culture-sensitive `IndexOf("&+")` of the PowerShell encoders, with the culture name                                                                 |
| `ampersand-search.txt` | `search-corpus.tsv`                            | a seeded sample of strings with their `IndexOf("&+")` and `LastIndexOf("&")` results                                                                                            |
| none                   | `icu-version.txt`                              | the ICU package the container's .NET used                                                                                                                                       |

Results escape every non-ASCII character, so a lone surrogate that the .NET engine produces stays visible.

In `tests/fixtures/blob/` (`UploadProbe.cs`), `plain-upload.jsonl` holds one line per case: a blob storage type (`BLOB_STORAGE_TYPE_AZURE` or `BLOB_STORAGE_TYPE_UNSPECIFIED`) and the `firstBlock` and `finalize` flags of `UploadLogFile`. Each line lists the requests the client sent, with their headers, content headers and body, and the exception the upload ended with. A content header that the HTTP transport adds later, such as a computed `Content-Length`, is not in the list. The metadata body's `uploaded_at` time is replaced with `<time>`.

In `tests/fixtures/feed/` (`FeedProbe.cs`), `cases.jsonl` holds one case per line: a name, a step id, a start line and the lines. A line is a string, `{"text", "times"}` for a repeated text, or an array of these parts joined. `frames.jsonl` holds, for each case, the websocket fragments of the message as base64 of their bytes, so a split UTF-8 sequence and the bytes .NET writes for a lone surrogate stay exact.

`tests/fixtures/unicode/simple-uppercase.txt` holds the simple uppercase mappings of the Unicode data that the runner's .NET release and its ICU library use. Its header names the source file. `lower-invariant.txt` (`Test lower`) holds one line per scalar value that `ToLowerInvariant` changes in the probe container: the code point and the lowered code points, in hexadecimal.

In `tests/fixtures/output/` (`OutputProbe.cs`), `cases.jsonl` holds one case per line: a name and the writes. A write is a list of parts joined: a hex string, or `{"hex", "times"}` for repeated bytes. A write ends where a read of the runner ends, because the child pauses after it. `lines.jsonl` holds, for each case and stream, the lines `ReadLine` returned.

In `tests/fixtures/docker/` (`WhichProbe.cs`), `which-cases.jsonl` holds one case per line: a name, the entries (`dir`, `file` or `link` with its `target`, each with an optional octal `mode`), PATH (`null` for unset), and optionally the current directory, variables to set (`env`) and variables the process must already have (`process_env`). `<root>` stands for the case's directory. `which-results.jsonl` holds, for each case, the path found or the exception type and message. The mode runs as the image's non-root user 1654, because root reads a directory whose mode refuses others. .NET removes a variable that it sets to an empty value, so `run.sh` gives the process `OPENRUNNER_PROBE_EMPTY` set to an empty value and the case checks it through `process_env`.

In `tests/fixtures/event/` (`EventProbe.cs`), `cases.tsv` holds one case per line: a name, a tab and the github context in job message form. The text after the tab goes to the reader unchanged, so its number tokens reach the runner's reader as written. `results-<machine>.jsonl` holds, for each case, the file bytes as lowercase hex (`null` when no file is written), or the stage that failed (`read` for the job message reader, `write` for the file) with the exception type and message. `<machine>` is the `uname -m` of the probe container, because the runner's conversion of the number 2^63 to a 64-bit integer differs between processors.

In `tests/fixtures/format/` (`FormatProbe.cs`), `cases.jsonl` holds one case per line (`name`, `format`, `args`) and `results.jsonl` holds each `output` string or `error` type and message.

In `tests/fixtures/which/` (`windows/Program.cs`), `windows-cases.jsonl` holds one case per line: a name, the command, the entries (`dir`, `file` or `link` with its `target`), the path variable, `PATHEXT` (`null` for unset), and optionally the current directory and variables to set (`env`). `<root>` stands for the case's directory. `windows-results.jsonl` holds, for each case, the path found or the exception type and message.

## Windows

`windows/` holds a project of its own, because the search for a program has a separate branch for Windows. `WindowsProbe.csproj` compiles `WhichUtil.cs` and the files it needs unchanged with `OS_WINDOWS`, and `Program.cs` calls `WhichUtil.Which(command, require: true)` for each case. Run it on Windows with the .NET SDK, from the root of the repository. `RunnerSource` is the `src` directory of the actions/runner checkout:

```bat
dotnet build -c Release -p:WarningsNotAsErrors=NU1903 -p:RunnerSource=C:\actions-runner\src -o C:\which-out tools\expr-probe\windows\WindowsProbe.csproj
dotnet C:\which-out\WindowsProbe.dll tests\fixtures\which\windows-cases.jsonl tests\fixtures\which\windows-results.jsonl
```

The user needs the right to create symbolic links.

`zip/` holds a second project for Windows. It unpacks archives with `ZipFile.ExtractToDirectory`, as `ActionManager` does with the archive of an action on Windows, and needs no runner source:

```bat
dotnet build -c Release -o C:\zip-out tools\expr-probe\zip\ZipProbe.csproj
dotnet C:\zip-out\ZipProbe.dll tests\fixtures\zip\cases.jsonl tests\fixtures\zip\results.jsonl
```

In `tests/fixtures/zip/`, `cases.jsonl` holds one case per line: a name and the `entries` of the archive (`name`, `data`, an octal Unix `mode`, `stored` for no compression). `edits` change bytes of the finished archive: each one writes `hex` at `offset` after every place that holds the bytes `at`. `cut` removes bytes from the end, and `raw` gives the whole file as hex. `results.jsonl` holds, for each case, the archive as hex, the exception type and message, and every file and directory below the case's directory. The archive is unpacked to `a/b` of that directory, so an entry that leaves it is in the list too.

`hash-files/probe.js` runs the script of `hashFiles` (`src/Misc/layoutbin/hashFiles/index.js`) on Windows with the Node.js version that OpenRunner downloads. It needs no .NET SDK:

```bat
node tools\expr-probe\hash-files\probe.js C:\actions-runner\src\Misc\layoutbin\hashFiles\index.js tests\fixtures\hash-files\windows-cases.json tests\fixtures\hash-files\windows-results.json
```

In `tests/fixtures/hash-files/`, `windows-cases.json` holds the file `trees` and the `cases` (a tree, the patterns and `follow` for `--follow-symbolic-links`). `windows-results.json` holds the same trees and, for each case, the lines that the script wrote, the hash (`null` when the script failed, empty when it found no file) and the exit code. `<root>` stands for the workspace; the comment at the top of the probe names the other marks.

## Run

Docker must run Linux containers, and both paths must be visible to Docker. On the project's OrbStack machine:

```sh
git clone https://github.com/actions/runner ../actions-runner
git -C ../actions-runner checkout "$(cat .github/upstream-runner.sha)"
orb -m openrunner-arm64 sh tools/expr-probe/run.sh ../actions-runner
```

Check the changed result lines with `git diff tests/fixtures/expressions tests/fixtures/masking tests/fixtures/blob tests/fixtures/feed tests/fixtures/unicode tests/fixtures/output tests/fixtures/docker tests/fixtures/event tests/fixtures/format`. The event results are per machine: run the script once on `openrunner-arm64` and once on `openrunner-amd64`. A user outside the `docker` group runs it with `sudo`, for example `orb -m openrunner-amd64 sudo sh tools/expr-probe/run.sh ../actions-runner`. Both machines give the same results for every other fixture.
