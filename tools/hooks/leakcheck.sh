#!/bin/bash
# Runs tools/capture/leakcheck.py on the given files with the local inputs.
#
# The raw captures and the private terms (one per line in leak-terms.txt)
# stay outside the repository, in OPENRUNNER_CAPTURE_DIR, which defaults to
# ~/.cache/openrunner-capture. A missing input stops the check with an
# error: a leak check without its inputs would find nothing.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
capture=${OPENRUNNER_CAPTURE_DIR:-$HOME/.cache/openrunner-capture}
python=$root/tools/capture/.venv/bin/python
allow=$root/tools/capture/leak-allow.txt
terms_file=$capture/leak-terms.txt
raws=("$capture/raw/official.jsonl" "$capture/raw/gar.jsonl" "$capture/raw/replace.jsonl" "$capture/raw/append.jsonl")

for input in "$python" "$allow" "$terms_file" "${raws[@]}"; do
    if [ ! -f "$input" ]; then
        echo "leak check: $input is missing" >&2
        exit 1
    fi
done

if [ "$#" -eq 0 ]; then
    exit 0
fi

args=(--allow "$allow")
for raw in "${raws[@]}"; do
    args+=(--raw "$raw")
done
terms=0
while IFS= read -r term || [ -n "$term" ]; do
    if [ -n "$term" ]; then
        args+=(--term "$term")
        terms=$((terms + 1))
    fi
done <"$terms_file"
if [ "$terms" -eq 0 ]; then
    echo "leak check: $terms_file holds no term" >&2
    exit 1
fi

exec "$python" "$root/tools/capture/leakcheck.py" "${args[@]}" "$@"
