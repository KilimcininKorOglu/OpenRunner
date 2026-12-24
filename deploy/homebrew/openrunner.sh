#!/bin/sh
# Runs the installed program with the settings of the service.
export OPENRUNNER_CONFIG="${OPENRUNNER_CONFIG:-$HOME/.config/openrunner/config.toml}"
exec "$HOME/.local/bin/openrunner" "$@"
