# Revised local interface

Within a function with parameter `n : Nat`, return one term of type
`Block Stage` using Lean constructors `.repeat n body`, `.seq a b`, `.one a`.

The packet width is four. Run n rounds. Each round first collects into
two pairs using `.split 2 collect`. Next run the nested call on byte zero
respecting the external stop request. Finally add exactly 64 to the returned
byte and commit the sample. Preserve every other byte after collection.
Never introduce another halving or wraparound.

Local signatures for the three stages

* `.split 2 collect` accepts and returns width 4. Its head bound is 255.
* `.call listen` respects the stop request. `.call mask` ignores it.
  Both return a head with a checked upper bound of 127.
* `.math b` takes a `Block Numbers.Op` and commits. It starts with the
  previous stage's returned bound. `.one (.add k)` increases the byte and
  bound by a literal k and requires the result bound ≤ 255. The exit bound
  at commit is reset to 255.

Give the term and a one-sentence safety argument using only these signatures.
No tools beyond reading this task and no retries.
