#!/bin/bash
# A stand-in for claude in macos-try.sh: says what it got.
echo "stand-in 中文 ${LANG:-no language}"
echo "$PATH" | cut -c1-60
while read -r line; do echo "got: $line"; done
