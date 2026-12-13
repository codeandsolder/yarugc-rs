#!/bin/bash

# If there are new files with headers that can't match the conditions here,
# then the files can be ignored by an additional glob argument via the -g flag.
# For example:
#   -g "!src/special_file.rs"
#   -g "!src/special_directory"

set -euo pipefail

# Check all the standard Rust source files
status=0
output=$(rg "^// Copyright (19|20)[\d]{2} (.+ and )?the (Xilem|YARUGC) Authors( and .+)?$\n^// SPDX-License-Identifier: Apache-2\.0$\n\n" --files-without-match --multiline -g "*.rs" .) || status=$?
if ((status > 1)); then exit "$status"; fi

if [ -n "$output" ]; then
	echo -e "The following files lack the correct copyright header:\n"
	printf '%s\n' "$output"
	echo -e "\n\nPlease add the following header:\n"
	echo "// Copyright $(date +%Y) the YARUGC Authors"
	echo "// SPDX-License-Identifier: Apache-2.0"
	echo -e "\n... rest of the file ...\n"
	exit 1
fi

echo "All files have correct copyright headers."
exit 0
