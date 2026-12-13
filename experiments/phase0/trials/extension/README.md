# Can an unfamiliar agent reason from a local contract?

Six evaluation contexts and one final decision reviewer, all from the same
model family. Five saw only one
prompt each and submitted once, with no execution, retries or parent
conversation. One auditor saw the three requested source files and could
run Lean. Two other agents helped implement the tree and control experiments
and are excluded from these seven. There were no human participants.

We wrote down [observable requirements](plan.md) and used positive examples
and counterexamples to check the answers. The table summarizes first
responses. The investigator encoded submitted witnesses as Lean terms and
added proofs. This tests the claims in the responses, **not** a participant's
ability to produce compilable Lean. One response per task cannot establish
reliability. Prompts state the relevant rules and often suggest the kind of
attack to look for.

| Prompt | First response and adjudication |
| --- | --- |
| [Stored token](views.md) | Correct. Duplicate the first lease, take one more byte, close, drop the second token and the first reader, write 99 to byte 2. The surviving reader sees 20. Byte 1 remains protected until its final lease drops. Reuse invalidates the old read. A span alone sees 99 after take, write, read at index 0. |
| [Callback change](interface.md) | Correct partition and all five judgments. The stop at C leaves A and B converted and C and D unconverted. Adding 192 would require the private bound 63. A declared 127 permits 64, which would wrap. A newly logged stop breaks provider verification even if the caller still passes against the old declaration. |
| [Recursive resource budgets](tree.md) | Correct. Gave two seven-node, height-four trees with different first failures under five slots and three frames. Both complete a left subtree before failing. The participant also found the one-node destructor entered one frame too deep. |
| [Control](transfer.md) | Correct. Of 13 requests the fourth, sixth, seventh and ninth refuse. Job 7 finishes true and 8 is cancelled. A delayed epoch-2 reply can resume a second suspension at epoch 5 if lookup ignores epochs. An unreleased job can remain held forever. |
| [Composition](compose.md) | Correct cleanup and disjointness judgments. The agent flagged a real ambiguity in the question. Ordered partition alone leaves open whether the stopping item completed. It evaluated both interpretations. The executable traversal stops **before** converting that item. This must appear in a contract if a client depends on it. |
| [Adversarial review](audit.md) | Both stronger claims refuted. A provider keeps key 7 and deletes 9 from a private list while returning 7 correctly. A copied lease name cannot keep bytes stable after release. The auditor also identified the initial model's missing distinctness condition on arbitrary books. |

## Replaying the evidence

Run `./check.sh` from the [package root](../../README.md). The following
statements are checked in the kernel. The review of natural language and
the decision to count each answer as correct remain judgments.

- [Views.Example.client and invalid](../../PhaseZero/Views.lean) check the
  stored-token trace. Independent rights and name copies differ after drop.
- [Published.Example.edits and stale](../../PhaseZero/Published.lean) check
  the edits. With a stale 63 guarantee the newer callback produces metadata
  [127,64]. Adding 192 in byte arithmetic gives [63,0].
- [ExtensionTrials](../../PhaseZero/ExtensionTrials.lean) contains the exact
  submitted shapes (`Trees.witness`), decision vector (`Jobs.race`), stale
  reply (`Jobs.attack`) and both reviewer counterexamples (`Audit`).
  The tree agent's counterexample differs from the implementer's six-node
  pair. Neither ordering in the agent's example hits both limits at once.
- [Stored.pipeline](../../PhaseZero/Stored.lean) accounts for both portions
  together, independent of where the split occurs. `Example.retained`
  checks rejection of an omitted pending lease and a duplicate drop.
  [Footprint.conserve](../../PhaseZero/Footprint.lean) requires that private
  rights initially be disjoint from client rights. Giving the provider a
  second claim on the same key violates that premise. Logging an inert name
  is fine. `Challenge.forwards` also checks a real transfer from a separate
  private supply.

## What changed

The first proof about returned keys was true but too weak for a claim
about hidden state. We now require a separate footprint interpretation and
balance law for such claims. The audit made the risk concrete, even when
private inventory length stays constant. We also added distinctness to
`Views.Valid` and proved it preserved from the initial empty book.
The composition task exposed a missing statement about the stop boundary
in its own prompt. We kept the original prompt so that gap remains visible.

A separate [decision reviewer](decision-review.md) compared the draft
against the nine modules and the trial files without rerunning Lean or
independently verifying response provenance. This seventh context found
three qualifications. Start comparing after issuance with a valid book
and disjoint rights. The callback law sees only interpreted rights at
boundaries. The isolated route needs permission even for a poll listed
after cancellation. We tightened the decision and added
`ExtensionTrials.Audit.baseline`. A new lease covers the final book but
reading through it in the initial book would have failed.

These are additional to the [six early contexts](../README.md),
[three region contexts](../regions.md) and
[two packet authors plus one packet reviewer](../composition-results.md).
Those rounds had different tasks and access. No pooled score, no
cross-model comparison, and no measurement of human trust.
