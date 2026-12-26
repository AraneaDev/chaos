#!/bin/sh
# What some people have as the first `php` on their path: the real one, with settings of their own.
exec php -d memory_limit=77M "$@"
