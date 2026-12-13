# Challenge the abstraction boundary

Inspect PhaseZero/Abstract.lean, PhaseZero/Published.lean and
PhaseZero/Views.lean. Someone wants to infer two policy claims.

1. If Verified holds and ownership keys on input are unique,
   the traversal's provider cannot keep a copy of a converted key in
   its private state, or cause another client to lose an obligation.
2. If a view was successfully issued and its owner retained the
   corresponding name, it always yields the original byte.

Are these claims entailed? If a claim is too strong, give a small concrete
counterexample and identify a defensible narrower statement or missing
premise. Distinguish copying an identity from duplicating authority.
Find any important proof or executable defects independently. No edits.
