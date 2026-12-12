#!/bin/sh
# Stands in for an interpreter in unit tests. It is committed and never rewritten, so no
# test executes a file it has just written. Tests link to it and put their answers in
# files beside the link, named after the link ($0 is the link's path).
me="$0"
echo "$1 $PWD" > "$me.args"
if [ -f "$me.oldpython" ]; then
    echo "Unknown option: -I" >&2
    exit 2
fi
if [ -f "$me.sleep" ]; then
    exec sleep 30
fi
if [ -f "$me.background" ]; then
    sleep 30 &
    echo $! > "$me.pid"
fi
cat "$me.answer"
if [ -f "$me.flood" ]; then
    exec yes x
fi
if [ -f "$me.fail" ]; then
    echo "ImportError: no importlib.metadata" >&2
    exit 1
fi
