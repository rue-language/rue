# Local interface given to the agent

A program controls one live byte. It starts awake with exclusive CPU access and
must return in that state. There is a single slot for a suspended computation
and at most one outstanding I/O. It runs a fixed number of rounds.

Write a single Lean term of type `Block Op`. Only the following constructors
are allowed. Use prefix application with parentheses as needed.

* `.skip` does nothing. `.one op` issues one instruction.
* `.seq left right` performs two blocks in order.
* `.repeat n body` executes body n times. The body must return the access
  and suspension state it starts with, even if n is zero.
* `.branch yes no` selects yes on an external stop flag, no otherwise. The
  flag is indexed by the number of completed waits. The two arms must
  return the same access and suspension state. Checking the flag does
  not access the byte.

Instructions of type `Op` are

* `.start` transfers access from CPU to device.
* `.stop` requests cancellation of a running transfer once. The device
  retains access and may still write.
* `.wait` completes a running or stopping transfer, restoring CPU access.
  It advances the round. A reply of some byte replaces the contents.
  A reply of none preserves them. Either is possible even after stop.
* `.park` suspends the computation with its current rights, leaving
  only `.wake` legal. Wake consumes the parked state and restores it.
* `.put v` writes a literal byte, and `.div d` replaces the byte with its
  unsigned quotient by a nonzero literal byte. Both require CPU access.

The expected observation consists of the final byte and the sequence of
instructions actually executed (including operands). Skip, seq, repeat and
branch are silent. This is an experiment in control and rights, not a
surface syntax proposal.
