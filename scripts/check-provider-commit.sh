#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only

set -euo pipefail

BINARY=${1:?usage: $0 <path to storage-provider-node>}
REPORTED=$("$BINARY" --version)
COMMIT=$(git rev-parse --short=11 HEAD)
echo "${REPORTED}"
if [[ "${REPORTED}" != *"-${COMMIT}" ]]; then
	echo "::error::storage-provider-node reports '${REPORTED}', which does not end with the checkout commit ${COMMIT}."
	exit 1
fi
