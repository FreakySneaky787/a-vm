#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Builds and checks wordcount in a Linux guest; exits 0 only if the result
# matches data/expected.txt.
set -eu
cd "$(dirname "$0")"
mkdir -p out
if ! cc -O2 -Wall -Werror -o out/wordcount src/wordcount.c >out/build.log 2>&1; then
    cat out/build.log >&2
    exit 1
fi
./out/wordcount <data/input.txt >out/result.txt
cmp out/result.txt data/expected.txt
echo "wordcount: ok ($(uname -sm))"
