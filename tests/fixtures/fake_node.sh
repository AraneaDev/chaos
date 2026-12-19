#!/bin/sh
# Stands in for Node in unit tests, as fake_python.sh does for an interpreter: tests link to
# it and put its answer in a file beside the link.
me="$0"
echo "$1|$PWD|$NODE_OPTIONS" > "$me.args"
if [ -f "$me.sleep" ]; then
    exec sleep 30
fi
cat "$me.answer"
