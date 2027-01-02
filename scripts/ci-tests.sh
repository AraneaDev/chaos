#!/bin/sh
# Prints the `--test` arguments for one part of the tests, for .github/workflows/ci.yml. Each file in
# tests/ is in exactly one part: a new one that is not named here is in `rest`.
#
#   scripts/ci-tests.sh PART
#   scripts/ci-tests.sh --python    the files of `rest` that run Python, again for other versions

set -eu

cd "$(dirname "$0")/.."

typescript_audits="schedule_typescript schedule_jest"
typescript="instrument_typescript samples_typescript session_jest session_typescript"
deep="deep_nesting"
php="instrument_php samples_php schedule_php session_php"
rust="build_rust doctests_rust instrument_rust samples_rust schedule_rust session_rust"
python="cli instrument limits loop mcp project put_back samples schedule select session skips"

arguments() {
    for name in "$@"; do
        if [ ! -f "tests/$name.rs" ]; then
            echo "ci-tests: there is no tests/$name.rs" >&2
            exit 1
        fi
        printf -- '--test %s ' "$name"
    done
    echo
}

# The names are words, so they split on purpose.
# shellcheck disable=SC2086
case ${1-} in
typescript-audits) arguments $typescript_audits ;;
typescript) arguments $typescript ;;
deep) arguments $deep ;;
php) arguments $php ;;
rust) arguments $rust ;;
--python) arguments $python ;;
rest)
    named=" $typescript_audits $typescript $deep $php $rust "
    rest=""
    for file in tests/*.rs; do
        name=$(basename "$file" .rs)
        case $named in
        *" $name "*) ;;
        *) rest="$rest $name" ;;
        esac
    done
    arguments $rest
    ;;
*)
    echo "ci-tests: name a part, see the top of this file" >&2
    exit 2
    ;;
esac
