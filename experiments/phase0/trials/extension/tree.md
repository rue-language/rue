# Resource contract task

A finite binary tree is copied in root-left-right order. Empty children
cost nothing. Each nonempty node consumes one stack frame for its entire
subtree and allocates one fresh slot, numbered from zero. Check stack
before allocation. Completed sibling trees keep their slots and release
their frames. Failure reports the first cause, attempted slot and
zero-based depth. It releases every allocated slot in reverse order.
Later destruction after success recurses right, left, parent and needs
one active frame per nonempty node on the current path.

A library exports just (node count, height in nodes). Without inspecting
any implementation, can you (1) decide success for given budgets, (2)
determine the first cause and release trace on failure, and (3) certify a
later destructor entered one frame deeper using the same frame limit?
Justify each answer. For any negative answer supply a concrete witness.
For (2) try to make the very same budgets and summary give different
failure causes, once after completing a nonempty left subtree. If possible
avoid simultaneous exhaustion. Include exact traces. No tools or edits.
