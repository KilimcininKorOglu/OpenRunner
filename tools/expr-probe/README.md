# Expression probe

The probe evaluates expressions with the expression library of actions/runner (`src/Sdk/DTExpressions2`) and writes the real results to `tests/fixtures/expressions/`. The `openrunner-expr` tests compare every result with OpenRunner. The actions/runner commit is in `.github/upstream-runner.sha`.

## Files

- `Program.cs`: reads a context and a case file and prints one JSON line per case. `ContextValue` and `Status` are ports of the runner's `ContextValueNode` and status functions; each cites its source file.
- `Probe.csproj`: the .NET project. Its assembly name is `Test`, because the Sdk project gives `InternalsVisibleTo("Test")` and `ParseException.Kind` is internal. It targets the .NET release of the runner.
- `run.sh`: builds the probe in the .NET SDK container that the script names by digest, and writes the result files.

## Inputs and results

In `tests/fixtures/expressions/`:

| Cases | Context | Memory limit | Results |
| --- | --- | --- | --- |
| `cases.tsv` | `context.json` | default (1 MiB) | `results.jsonl` |
| `memory-cases.tsv` | `context.json` | 100 bytes | `memory-results.jsonl` |
| `typed-cases.tsv` | `context.typed.json` (job message form) | default | `typed-results.jsonl` |
| `tokens.tsv` | none | none | `tokens-results.jsonl` |

A case line is `<job status>\t<expression as a JSON string>`. A token line is `<template or context>\t<JSON>`; the probe reads it with the runner's `JsonUtility`. Long cases are not stored: `Generated()` in `Program.cs` builds them, and the Rust test builds the same text from the case name.

The typed cases run in order on one context object, so a dictionary keeps the lookup index that its first lookup built.

`tests/fixtures/unicode/simple-uppercase.txt` holds the simple uppercase mappings of the Unicode data that the runner's .NET release and its ICU library use. Its header names the source file.

## Run

Docker must run Linux containers, and both paths must be visible to Docker. On the project's OrbStack machine:

```sh
git clone https://github.com/actions/runner ../actions-runner
git -C ../actions-runner checkout "$(cat .github/upstream-runner.sha)"
orb -m openrunner-arm64 sh tools/expr-probe/run.sh ../actions-runner
```

Check the changed result lines with `git diff tests/fixtures/expressions`.
