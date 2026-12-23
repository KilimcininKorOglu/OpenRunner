#!/bin/sh
# Records the expression, masking, blob upload, live feed, process output,
# event payload and docker path fixtures with the actions/runner Sdk library
# (Expressions2, SecretMasker, ValueEncoders, ResultsHttpClient,
# TimelineRecordFeedLinesWrapper, context data) and Runner.Sdk (WhichUtil).
# Usage: tools/expr-probe/run.sh RUNNER_CHECKOUT
# Run it where docker runs Linux containers; the paths must be visible to docker.
# The event results file is named after the machine (uname -m).
set -eu

runner=$(cd "$1" && pwd)
here=$(cd "$(dirname "$0")" && pwd)
fixtures=$(cd "$here/../../tests/fixtures/expressions" && pwd)
masking=$(cd "$here/../../tests/fixtures/masking" && pwd)
blob=$(cd "$here/../../tests/fixtures/blob" && pwd)
feed=$(cd "$here/../../tests/fixtures/feed" && pwd)
unicode=$(cd "$here/../../tests/fixtures/unicode" && pwd)
output=$(cd "$here/../../tests/fixtures/output" && pwd)
docker_fixtures=$(cd "$here/../../tests/fixtures/docker" && pwd)
event=$(cd "$here/../../tests/fixtures/event" && pwd)
format=$(cd "$here/../../tests/fixtures/format" && pwd)
image=mcr.microsoft.com/dotnet/sdk:8.0@sha256:1b955f179b02df4f0eb5fadedaa898cbe44d620a64aab52eec72c8e91d1355b5

docker run --rm \
    -v "$runner/src:/runner:ro" \
    -v "$here:/probe:ro" \
    -v "$fixtures:/fixtures" \
    -v "$masking:/masking" \
    -v "$blob:/blob" \
    -v "$feed:/feed" \
    -v "$unicode:/unicode" \
    -v "$output:/output" \
    -v "$docker_fixtures:/docker" \
    -v "$event:/event" \
    -v "$format:/format" \
    "$image" sh -ec '
        mkdir -p /tmp/runner/Runner.Sdk /tmp/probe
        cp -R /runner/Sdk /runner/Directory.Build.props /tmp/runner/
        cp -R /runner/Runner.Sdk/Util /runner/Runner.Sdk/ITraceWriter.cs /tmp/runner/Runner.Sdk/
        cp /probe/Program.cs /probe/MaskProbe.cs /probe/UploadProbe.cs /probe/FeedProbe.cs /probe/OutputProbe.cs /probe/WhichProbe.cs /probe/TemplateProbe.cs /probe/EventProbe.cs /probe/FormatProbe.cs /probe/Probe.csproj /tmp/probe/
        # NuGet audit stays on, but an advisory on a package the runner pins
        # (NU1903) stays a warning: the probe runs the runner source as it
        # is. The build log is printed only when the build fails.
        dotnet build -c Release -p:WarningsNotAsErrors=NU1903 -o /tmp/out /tmp/probe/Probe.csproj > /tmp/build.log 2>&1 || { cat /tmp/build.log; exit 1; }
        cd /fixtures
        dotnet /tmp/out/Test.dll context.json cases.tsv > results.jsonl
        dotnet /tmp/out/Test.dll context.json memory-cases.tsv 100 > memory-results.jsonl
        dotnet /tmp/out/Test.dll context.typed.json typed-cases.tsv 0 > typed-results.jsonl
        dotnet /tmp/out/Test.dll tokens tokens.tsv > tokens-results.jsonl
        dotnet /tmp/out/Test.dll template template-context.json template-cases.jsonl > template-results.jsonl
        dotnet /tmp/out/Test.dll trace context.json cases.tsv 0 > traces.jsonl
        dotnet /tmp/out/Test.dll trace context.json memory-cases.tsv 100 > memory-traces.jsonl
        dotnet /tmp/out/Test.dll trace context.typed.json typed-cases.tsv 0 > typed-traces.jsonl
        dotnet /tmp/out/Test.dll template-trace template-context.json template-cases.jsonl > template-traces.jsonl
        cd /masking
        dotnet /tmp/out/Test.dll encode encode-values.jsonl > encode-results.jsonl
        dotnet /tmp/out/Test.dll mask cases.jsonl > results.jsonl
        dotnet /tmp/out/Test.dll words > word-characters.txt
        dotnet /tmp/out/Test.dll class "\\d" > digit-characters.txt
        dotnet /tmp/out/Test.dll class "\\s" > space-characters.txt
        dotnet /tmp/out/Test.dll ampersand > ampersand-search.txt
        dotnet /tmp/out/Test.dll search-corpus ampersand-search.txt sample 10000 > search-corpus.tsv
        dpkg-query -W -f "\${Package} \${Version}\n" "libicu[0-9]*" > icu-version.txt
        cd /blob
        dotnet /tmp/out/Test.dll upload > plain-upload.jsonl
        cd /feed
        dotnet /tmp/out/Test.dll feed cases.jsonl > frames.jsonl
        cd /unicode
        dotnet /tmp/out/Test.dll lower > lower-invariant.txt
        dotnet /tmp/out/Test.dll upper > upper-invariant.txt
        cd /output
        dotnet /tmp/out/Test.dll output cases.jsonl > lines.jsonl
        cd /event
        dotnet /tmp/out/Test.dll event cases.tsv > results-$(uname -m).jsonl
        cd /format
        dotnet /tmp/out/Test.dll format cases.jsonl > results.jsonl
        cd /docker
        # Not root: root reads every directory, so a closed PATH entry
        # would not refuse it. 1654 is the image'"'"'s app user.
        # .NET removes a variable that it sets to an empty value, so the
        # empty variable comes from the process environment.
        HOME=/tmp OPENRUNNER_PROBE_EMPTY= setpriv --reuid=1654 --regid=1654 --clear-groups \
            dotnet /tmp/out/Test.dll which which-cases.jsonl > which-results.jsonl
    '
