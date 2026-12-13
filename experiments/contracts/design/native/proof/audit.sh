#!/bin/sh
# Re-read pinned examples even when an older .olean is available.
set -eu
cd "$(dirname "$0")"
lake build
lake env lean -DwarningAsError=true ./Examples.lean
lake env leanchecker -v Literals Source X86 Correct Validate Layout Examples Call Score Shift Memory Borrow Take Transfer Lifetime CheckMemory Pages Release Destructor Reclaim CheckRelease Witness
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
set -- extend safe_total lower executes accepted validation_sound unique_bytes installed image_sound Layout.mapped \
  Examples.checked_distance Examples.checked_rank Examples.checked_pairs Examples.distance_rule \
  Examples.ranking_rule Examples.pairs_rule Examples.native_gap Examples.native_ranking \
  Examples.native_pairs Examples.tie_counterexample Call.compose Call.store_exact Call.audition \
  Score.offsets Score.reduce_body Score.sum_loop Score.energy_sum Score.sum_bound Score.linked Score.prepares Score.decision \
  Shift.copy_ok Shift.copy_mapped Shift.copy_fault Buffer.read_eq Buffer.roundtrip \
  Buffer.store_load Buffer.mapped_write Buffer.extent Buffer.index_ok Buffer.index_trap \
  Buffer.read_attack Buffer.fetch_ok Buffer.borrowed_decision Buffer.installed Buffer.no_write \
  Buffer.tail_extent Buffer.remove_ok Buffer.slot_frame Buffer.slot_shift Buffer.reborrow \
  Buffer.relocate Buffer.extract_perm Buffer.transfer Buffer.discarded Buffer.kept \
  Buffer.survives Buffer.score_after_release Buffer.accepts Buffer.pick_ok \
  Buffer.ready_sound Buffer.Witness.prepared Buffer.Witness.alias_rejected Buffer.Witness.overlap \
  Buffer.Pages.contained Buffer.Pages.disjoint Buffer.Pages.end_bound Buffer.Pages.pairwise \
  Buffer.Pages.erase_append Buffer.Pages.erase_at Buffer.Pages.erase_ok Buffer.Pages.execute_ok \
  Buffer.Pages.run_eq Buffer.Pages.run_ok Buffer.Pages.execute_prefix Buffer.Pages.failure \
  Buffer.Pages.underflow Buffer.Release.storage_ok Buffer.Release.good Buffer.Release.part \
  Buffer.Release.unrounded Buffer.Release.apart Buffer.Release.untouched Buffer.Release.Header.preserve \
  Buffer.Release.leaf_ok Buffer.Release.walk_ok Buffer.Release.Ready.member Buffer.Release.Ready.good \
  Buffer.Release.log_order Buffer.Release.destroy_ok Buffer.Release.after_take \
  Buffer.Release.separate_order Buffer.Release.unique_pages Buffer.Release.gone \
  Buffer.Release.kept_alive Buffer.Release.transfer_and_drop Buffer.Release.prepared_sound \
  Buffer.Witness.release_ready Buffer.Witness.stack_safe Buffer.Witness.padding Buffer.Witness.concrete_drop
{
  echo "import Witness"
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
