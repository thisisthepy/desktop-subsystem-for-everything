#!/usr/bin/env bash
# What the Discord server is told: the channel that an issue's form names, no picture and no mention of anybody,
# and versions alone, without the images of Android.
set -euo pipefail
cd "$(dirname "$0")/../.."
if command -v uv > /dev/null 2>&1; then python=(uv run --no-project python); else python=(python3); fi
"${python[@]}" scripts/tests/discord_notify_test.py
