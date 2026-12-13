#!/bin/bash

set -euo pipefail
[[ $# == 1 && ( $1 == true || $1 == false ) ]] || { echo 'usage: debug_assertions.sh true|false' >&2; exit 2; }
expected=$1

# Check all the standard Rust source files
status=0
output=$(rg "debug_assertions" -g "*.rs" .) || status=$?
if ((status > 1)); then exit "$status"; fi

if [ -z "$output" ]; then
	if [ "$expected" = "true" ]; then
		echo "Could not find any debug_assertions usage in Rust code."
		echo "The CI script must be modified to not expect usage."
		echo "Change the declared debug_assertions expectation in CI."
		exit 1
	else
		echo "Expected no debug_assertions usage in Rust code and found none."
		exit 0
	fi
else
	if [ "$expected" = "true" ]; then
		echo "Expected debug_assertions to be used in Rust code and found it."
		exit 0
	else
		echo "Found debug_assertions usage in Rust code."
		echo ""
		printf '%s\n' "$output"
		echo ""
		echo "The CI script must be modified to expect this usage."
		echo "Change the declared debug_assertions expectation in CI."
		exit 1
	fi
fi
