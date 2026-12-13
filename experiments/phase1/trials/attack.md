# Adversarial edit

We want to reuse a proof for a whole control graph after cloning or
reordering basic blocks. Label 0 is the entry in both graphs. Jumps pass
ordered ordinary and linear arguments, evaluated simultaneously. Every
block runs straight-line instructions followed by a jump, a two-way
branch or an exit. The result and effects are observable.

Our proposed validator takes a map from edited labels to original
labels. Every block in the edit must map to an existing block with
identical instructions and exit or branch kind, and the ordered targets
must map back to the old ordered targets. Both graphs independently
passed ordinary typing and linear resource checks. No further comparisons.

Is this enough? Give small concrete counterexamples even if data and
resources are well-typed, and state a repair. Your only input is this
prompt. No execution, edits or retry.
