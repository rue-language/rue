# Should a transfer require a marker?

See also [the playlist trial](../COLLECTIONS.md#what-the-agents-tried) comparing borrowing and consuming loops.

Four independent agents wrote code from two prompts. Each had the shared task, syntax examples and a short rule for one dialect. Each supplied a single submission without reading the compiler, the alternatives or the hidden tests. The files here preserve those submissions. The checker and tests evolved during the experiment. This is a small usability pilot with one agent per cell.

| Task | Explicit transfers | Implicit transfers | Inputs per submission |
| --- | --- | --- | ---: |
| [Filter and collapse sensor readings](task.txt) | [4 markers](explicit.ruex) | [No markers](implicit.ruex) | 1,555 |
| [Turn a copyable report into an owning one](refactor.txt) | [3 markers](refactor-explicit.ruex) | [No markers](refactor-implicit.ruex) | 366 |

Both dialects require `borrow name` for a borrowed parameter. The explicit prompt required `move name` for every transfer of an existing buffer or owning struct. The implicit prompt said an ordinary name in the same position consumes the source. Both rules let scalars copy and fresh results transfer directly.

All four submissions passed the native and Lean comparisons. The sensor domain contains every stream of length 0 through 4 over six boundary bytes. The archive test uses every stream of length 0 through 5 over three bytes, a repeated 256-byte ramp and 5,000 zeros. The tests compare output, result and release traces, and check against independent task-specific references. The second task also checks that the new nested owner is released.

On empty input, the explicit sensor program hands off the filtered packet and builds a replacement. The implicit program returns the old packet and must first destroy an unused temporary. The observed release orders are `[0,1]` and `[1,0]`. Both are correct. These are different algorithms. Erasing the markers in each explicit source and rechecking in implicit mode produces its identical plan.

**Keep explicit transfer as the default for now.** The results show no first-submission advantage for either rule. The reason to prefer a marker is visible in [the representation change test](../test_design.py). An opaque library type gains an owning buffer. The implicit client still compiles with `send(m)` when there is no later use. The explicit client must change to `send(move m)`, making the new transfer visible in review. The syntax costs three to four words in the trial programs. Try the alternative with `python3 -m design run --implicit --lean design/trials/implicit.ruex` from `experiments/contracts`.

The application agent separately found nested guards awkward when validating booking intervals. That led to short-circuit conjunction in positive guards. Adversarial reviewers found stale transitive interface checks, collisions between generated and source names, and a private type changing the interpretation of a client's `if`. The regression tests cover these failures. A remaining pressure point is the need for parallel buffers to represent arrival and departure counts.
