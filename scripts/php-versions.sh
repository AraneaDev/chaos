#!/bin/sh
# Runs tests/session_php.rs, tests/schedule_php.rs and tests/samples_php.rs with each supported PHP
# that this machine does not need to have, in the official images, and with each supported PHPUnit.
#
#   scripts/php-versions.sh [VERSION...]
#
# The versions are 8.4, 8.5 and 8.6 unless you name others. It needs Docker, cargo and composer. The
# containers have no network and can only write to a folder that is deleted afterwards. An image or
# a PHPUnit that cannot run is named, and then the script fails.

set -eu

root=$(cd "$(dirname "$0")/.." && pwd -P)
cache=${CHAOS_TEST_VENDOR:-$HOME/.cache/chaos-dev/php}
[ $# -gt 0 ] || set -- 8.4 8.5 8.6

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
trap 'exit 130' INT TERM HUP

cd "$root"
# The tests start `php` by its name, so the program can run where that is another one.
cargo test --test session_php -- --ignored --exact installs_every_phpunit
# program TEST
program() {
    found=$(cargo test --test "$1" --no-run --message-format=json 2>/dev/null |
        sed -n "s/.*\"executable\":\"\([^\"]*$1-[^\"]*\)\".*/\1/p" | tail -n 1)
    if [ ! -x "$found" ]; then
        echo "php-versions: cannot find the test program $1" >&2
        exit 1
    fi
    echo "$found"
}
session=$(program session_php)
schedule=$(program schedule_php)
samples=$(program samples_php)

# in_container VERSION PHPUNIT PROGRAM...
in_container() {
    version=$1
    phpunit=$2
    shift 2
    docker run --rm --init --network none \
        --memory 2500m --memory-swap 2500m --cpus 1 \
        --user "$(id -u):$(id -g)" \
        --volume "$root:$root:ro" \
        --volume "$session:/session_php:ro" --volume "$schedule:/schedule_php:ro" \
        --volume "$samples:/samples_php:ro" \
        --volume "$cache:/vendor:ro" --volume "$scratch:/tmp" \
        --env HOME=/tmp --env CHAOS_TEST_VENDOR=/vendor \
        --env "CHAOS_TEST_PHPUNIT=$phpunit" --env "PHP_INI_SCAN_DIR=:/tmp/$version/ini" \
        "php:$version-cli" "$@"
}

# Builds the extensions that an image leaves out, from the source that it does have: forks need
# `pcntl`, and PHPUnit needs `mbstring`, which the images from 8.6 on are without.
# shellcheck disable=SC2016
build='
for extension in pcntl mbstring; do
    if php -r "exit((int) extension_loaded(\$argv[1]));" "$extension"; then
        mkdir "/tmp/$1/$extension"
        cd "/tmp/$1/$extension"
        tar -xf /usr/src/php.tar.xz --strip-components 3 --wildcards "*/ext/$extension"
        phpize
        if [ "$extension" = mbstring ]; then ./configure --disable-mbregex; else ./configure; fi
        make
        echo "extension=$PWD/modules/$extension.so" >"/tmp/$1/ini/$extension.ini"
    fi
done
'
# Without one of these, tests pass that have tested nothing.
# shellcheck disable=SC2016
has_all='exit((int) !(extension_loaded("pcntl") && extension_loaded("mbstring")));'

results=""
failed=0
for version in "$@"; do
    image="php:$version-cli"
    if ! docker image inspect "$image" >/dev/null 2>&1 && ! docker pull --quiet "$image"; then
        results="$results
PHP $version: there is no image $image"
        failed=1
        continue
    fi
    mkdir -p "$scratch/$version/ini"
    if ! in_container "$version" 12 sh -ec "$build" build "$version" >"$scratch/build.log" 2>&1 ||
        ! in_container "$version" 12 php -r "$has_all"; then
        tail -n 5 "$scratch/build.log" >&2
        results="$results
PHP $version: FAILED, an extension that the tests need cannot be built"
        failed=1
        continue
    fi
    found=$(in_container "$version" 12 php -r "echo PHP_VERSION;")
    # The images have no git, which the sample of a project in a repository needs.
    for phpunit in 12 13; do
        echo "== PHP $found, PHPUnit $phpunit"
        if in_container "$version" "$phpunit" /session_php --test-threads 2 &&
            in_container "$version" "$phpunit" /schedule_php --test-threads 1 &&
            in_container "$version" "$phpunit" /samples_php --test-threads 1 --skip a_project_below_the_root; then
            outcome=passed
        else
            outcome=FAILED
            failed=1
        fi
        results="$results
PHP $found, PHPUnit $phpunit: $outcome"
    done
done
echo "$results"
exit "$failed"
