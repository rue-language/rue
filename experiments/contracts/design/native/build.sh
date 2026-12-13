#!/bin/sh
# Compile once with the standard library and binutils. Emission of user
# programs subsequently needs just this executable, including on an empty PATH.
set -eu
if [ "$#" != 1 ]; then echo "usage: sh build.sh /path/to/ruec" >&2; exit 2; fi
case $1 in /*) output=$1;; *) output=$PWD/$1;; esac
cd "$(dirname "$0")"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
sh runtime.sh "$work"
export RUE_RUNTIME="$work"
# The generated symbol lookup has a panic location. Do not embed a
# randomly named temporary directory in the compiler's diagnostic.
rustc --edition 2021 --remap-path-prefix "$work=runtime" \
    -C opt-level=2 -C overflow-checks=yes main.rs -o "$output"
if [ "${RUE_TEST:-0}" = 1 ]; then
    rustc --edition 2021 --test main.rs -o "$work/tests"
    "$work/tests"
fi
