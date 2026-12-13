# Borrowing two ranges

Programs are Lean terms of type `List (Side × Act)` (ordinary Lean list
and pair literals). There are two independent, lexically bound regions
`.left` and `.right`, both nonempty. Access starts and must finish awake and
CPU-owned on both. A pair chooses a region for the next action. No other
way to name memory is available. Offsets start at zero in each region.

* `.start` transfers its entire region to a device.
* `.park` suspends just this worker. Until `.wake`, only wake is allowed
  on its region. Wake resumes once and preserves device status.
* `.stop` asks a device to cancel an active transfer once.
* `.wait` accepts an active or stopping transfer, applying its final
  reply before granting CPU access. Absent reply preserves bytes.
  A present reply can overwrite any or all bytes, even after stop.
* `.set i v` stores literal byte v at local offset i. `.half` halves all
  bytes, rounding down. Both require CPU access.

Task A. Start a transfer on the left and park it. While parked, halve
the right side and replace its first byte with 7. Then wake the left
worker, request cancellation and complete. The left must retain any late
writes except its first byte must end up zero. Each action must be
necessary. Return your first term and explain one ordering hazard in a
sentence. No tools beyond this prompt, no edits or retries.
