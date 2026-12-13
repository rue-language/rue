# Phase One · first block author

Assume one block with two ordinary slots [flag, byte] and three distinct
linear slots [A,B,C]. Indices start at zero. An edge to block 1 is written
`⟨1, ⟨values, rights⟩⟩` where each list is a simultaneous selection of
source slot indices. Each linear slot must occur exactly once per edge.
`.branch i yes no` tests the boolean in value slot i. The destination
takes values [byte,byte] and all three linear arguments in order of use.

Give one terminator which passes [C,A,B] on true and [B,C,A] on false.
Can we replace the second edge with the first after checking arities,
types and linearity? Give a witness. Explain the difference between a
repeated argument and a repeated use across alternative edges. Answer
from this local contract only, with no execution or retry.
