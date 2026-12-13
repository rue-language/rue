# Author trial

Given only interface.md, implement a block parameterized by n : Nat. In each
of n rounds submit a transfer, park once and wake once, then consult the
stop flag. If stopping, request cancellation and ensure the returned byte
is zero. Otherwise halve the returned value (round down). Include exactly
one wait per round and no extra instructions. Work for any initial byte,
arbitrary stop flags and any device replies. Give just the term first,
then a short note on any ambiguity. No tools, other files or retries.
