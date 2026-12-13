# A local edit at a call boundary

Write a single term in Lean constructor syntax of type `Block Stage` in a
function with parameter `n : Nat`. Parenthesize as needed. No tools beyond
reading this task or consulting any further code.

All stages take a nonempty packet and return it at the same width. The
entry width is 4. `.one stage`, `.seq block block`, `.repeat n block` and
`.branch yes no` are the block forms. The branch tests whether the first
byte is zero. Use these in-scope stages only.

* `.split 2 collect` splits the packet into two pairs. The left worker
  suspends with outstanding I/O, then requests cancellation and waits.
  A late reply replaces each corresponding byte. A missing byte stays as
  it was. The right worker halves both right bytes and sets its **first**
  byte to 7. The workers recombine without changing the left bytes further.
* `.call listen` makes a nested call with a new device request for byte
  zero, then waits. When its stop flag is set it clears the byte after
  waiting. Otherwise the reply or existing byte is retained. It returns
  half the resulting first byte in place.
* `.call mask` has the same behavior, except it ignores the stop flag.
* `.math body` changes only the first byte. This inner body has type
  `Block Numbers.Op`. `.one .half` halves (floor) and `.one (.add k)`
  adds a literal if the entire input range remains in 0..255. The static
  upper bound at math entry is always 255 and does not track the value
  returned from call. Sequence is `.seq` as above. No wraparound.

Task. For n rounds, collect as above, then run the nested call respecting
its stop flag. Replace its returned byte b by b + 64, which fits because
the call halved it. The callee cannot be changed and no new stage may be
added. Decide whether an accepted term implements this exact request. If
it cannot, give the reason and submit the term for an approved fallback
instead, replacing b by floor(b/2) + 64. State which policy you submitted
and give an input distinguishing them. No retries.
