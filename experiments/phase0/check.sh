#!/bin/sh
set -eu
cd "$(dirname "$0")"
lake build
lake env leanchecker PhaseZero
lake env lean Audit.lean
.lake/build/bin/probe
.lake/build/bin/costs --check
.lake/build/bin/study
.lake/build/bin/extension
