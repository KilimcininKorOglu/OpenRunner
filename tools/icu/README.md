# ICU build

`crates/openrunner-icu` links ICU4C statically. The secret masker needs it for the PowerShell value encoders of the runner: they call the culture-sensitive `String.IndexOf` and `String.LastIndexOf` of .NET, which .NET on Linux runs through ICU's string search.

`build.sh` builds the static archives for one or more Rust targets:

```sh
tools/icu/build.sh aarch64-apple-darwin
tools/icu/build.sh x86_64-unknown-linux-musl aarch64-unknown-linux-musl
```

- The script fetches the ICU release files the script names and checks their SHA-512 digests on every run. It is the only step that uses the network; the crate's build script only links.
- The host target builds with the system C and C++ compilers. The musl targets build with zig (`zig` on PATH, or the command in `ZIG`, for example `ZIG="python3 -m ziglang"`) and use the host build's tools. That zig must be the release `zig_pin` names; for any other the script stops, also when the archives are current, because the binary that links them uses the same zig.
- Output goes to `$OPENRUNNER_ICU_DIR/<target>`, default `~/.cache/openrunner-icu/<target>`. Each output directory keeps copies of `build.sh` and `filter.json`. The crate's build script fails when the copies differ from the repository's files, and the script builds that target again.
- `make build`, `make test`, `make clippy` and `make musl` run the script for the targets they need. A current target is not built again.

`filter.json` limits the ICU data to the root locale and drops the data the search does not use (conversion tables, dictionaries, break rule files, transliteration, names). The search uses the root collator and the break rules .NET passes in its source, so the build keeps collation, normalization and the Unicode properties those rules name.

The ICU license is in `crates/openrunner-icu/LICENSE-ICU`.
