#!/bin/sh
# Re-read pinned examples even when an older .olean is available.
set -eu
cd "$(dirname "$0")"
lake build
lake env lean -DwarningAsError=true ./Examples.lean
lake env leanchecker -v Literals Source X86 Correct Validate Layout Examples Call Score
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
set -- extend safe_total lower executes accepted validation_sound unique_bytes installed image_sound Layout.mapped \
  Examples.checked_distance Examples.checked_rank Examples.checked_pairs Examples.distance_rule \
  Examples.ranking_rule Examples.pairs_rule Examples.native_gap Examples.native_ranking \
  Examples.native_pairs Examples.tie_counterexample Call.compose Call.store_exact Call.audition \
  Score.offsets Score.reduce_body Score.sum_loop Score.energy_sum Score.sum_bound Score.linked Score.prepares Score.decision
{
  echo "import Score"
  echo "import Layout"
  for name do echo "#print axioms Kernel.$name"; done
} > "$tmp/Check.lean"
lake env lean -DwarningAsError=true "$tmp/Check.lean" > "$tmp/report" || { cat "$tmp/report" >&2; exit 1; }
while read -r line; do
  case $line in
    *"does not depend on any axioms") ;;
    *"depends on axioms: ["*"]")
      deps=$(printf '%s\n' "$line" | sed 's/.*\[//;s/\]//;s/,/ /g')
      for dep in $deps; do
        case $dep in
          propext|Classical.choice|Quot.sound) ;;
          *) echo "$line" >&2; exit 1;;
        esac
      done;;
    *) echo "$line" >&2; exit 1;;
  esac
done < "$tmp/report"
for name do grep -Fq "'Kernel.$name' " "$tmp/report"; done
echo "PASS checked dependencies of $# native theorems"
