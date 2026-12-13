#!/bin/sh
# Build the cross-package proofs separately. Neither library depends on the other.
set -eu
cd "$(dirname "$0")"
(cd ../phase0 && lake build PhaseZero.PacketTrial PhaseZero.Recursive)
lake build PhaseOne.Packet PhaseOne.Tree
export LEAN_PATH="$PWD/../phase0/.lake/build/lib/lean${LEAN_PATH:+:$LEAN_PATH}"
lake env lean -DwarningAsError=true -o .lake/build/lib/lean/Bridge.olean Bridge.lean
lake env leanchecker Bridge
lake env lean --stdin <<'LEAN'
import Lean
import Bridge
open Lean
run_cmd do
  for n in [``Bridge.packets, ``Bridge.Trees.trees] do
    for ax in ← collectAxioms n do
      unless [``propext, ``Quot.sound, ``Classical.choice].contains ax do
        throwError "{n} depends on {ax}"
  logInfo "Audited packet and tree correspondence"
LEAN
