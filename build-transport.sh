#!/usr/bin/env bash
set -euo pipefail
project=$(cd "$(dirname "$0")" && pwd)
exec bash "$project/cext" build "$project/modules/virtqueue" "$2"
