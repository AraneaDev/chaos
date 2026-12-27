#!/bin/sh
# Stands in for the shim of a version manager. Tests link to it as `shims/cargo` and `shims/rustc`,
# and it starts the program with that name in `tools/bin` beside `shims`.
exec "$(dirname "$0")/../tools/bin/$(basename "$0")" "$@"
