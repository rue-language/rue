# Questions before implementation

This extension tests semantic choices. Each witness is a computation on
mathematical objects in Lean. We want the smallest distinction that lets a
client prove the observation. Rejecting all clients is a failure.

1. A stored token must still read the same bytes after the parser advances,
   dies, another reader leaves and an unrelated byte changes. Can we let an
   owner revoke it? Compare a producer-scoped loan, a range resolved by an
   owner on demand and independently retained read access. Force address
   reuse. Observe reads, refusal, which writes go through and when storage
   can be reclaimed. Challenge a client to retain a view across those steps.
2. Can an abstract traversal be checked once? Compare inspecting callback
   bodies with using a declared interface verified at the provider. Change a
   private fact without changing that interface. Vary authority and effect
   requirements independently. Observe per-item ownership, ordered effects,
   failure obligations and a downstream numeric precondition. Require a
   nontrivial provider and an edit that makes the client unsafe if accepted.
3. Build a branching tree. Vary depth and available storage independently.
   Observe the result or explicit failure reason and the precise acquisition
   and destruction order, including failures in the right subtree. Test
   whether a smaller summary suffices and account for cleanup workspace.
4. Follow a resource through ordinary call, suspension, handling and transfer.
   Observe custody, effect permission, rejected replays and exactly who may
   discharge a pending obligation. Compare sharing a rule for transfer with
   identifying possession of control and permission. Probe cancellation and
   a race. Specify atomicity, scheduling assumptions and progress limits.

For each case we want a general argument, a positive run and an executable
way to distinguish a weaker claim. Give fresh agents only the local rules
for client tasks. Keep the original prompts and report first attempts,
including mistakes and any ambiguity. Reviewers may see the proof artifacts
in a separate task. These are qualitative probes, not population estimates.
