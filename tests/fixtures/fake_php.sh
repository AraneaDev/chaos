#!/bin/sh
# Stands in for PHP in unit tests, as fake_node.sh does for Node: tests link to it and put its
# answer in a file beside the link. Each start adds a line to the `.starts` file.
me="$0"
# The code after `-r` has more lines than one.
[ "$1" = "-r" ] && set -- "$1" "..."
echo "$1 $2|$PWD" >> "$me.starts"
if [ -f "$me.sleep" ]; then
    exec sleep 30
fi
cat "$me.answer"
