#!/bin/sh
set -eu
cd "$(dirname "$0")"
lake build
lake env leanchecker PhaseOne
lake env lean Audit.lean
