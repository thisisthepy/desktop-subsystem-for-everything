#!/usr/bin/env bash
# x_nfr6: every package has the notices of all that is in it, and nothing in it is under a licence
# that does not go with the project's (licences_test.py). Needs Cargo, and builds nothing.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
RELEASE_FILES="$(bash .github/scripts/release/assets.sh names --version 0.0.1 --hosts "windows-x64 linux-arm64 macos-arm64 dsw-windows-x64 dsg-windows-x64 dsg-linux-x64")"
export RELEASE_FILES
if command -v uv >/dev/null; then
    uv run --no-project python scripts/tests/licences_test.py
    uv run --no-project python subsystems/dsg/userland/tests/licences_test.py
else
    python3 scripts/tests/licences_test.py
    python3 subsystems/dsg/userland/tests/licences_test.py
fi
