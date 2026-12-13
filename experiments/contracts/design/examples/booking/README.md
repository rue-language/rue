# How much did the room cost?

Each pair of input bytes requests a room for a half-open interval of five-minute slots. A service day runs from boundary 0 through boundary 240. A booking must end at or before 240 and strictly after it starts. A trailing unpaired byte counts as one rejection. The invoice charges once per occupied slot, even when several reservations overlap.

Run from `experiments/contracts` after setting up [the prototype](../../README.md).

```sh
example=design/examples/booking
python3 -c 'import sys; sys.stdout.buffer.write(bytes([0,6,3,10,10,15,5,5,239]))' |
    python3 -m design run --provide Tariff=graduated \
        "$example/prices.ruex" "$example/calendar.ruex" "$example/app.ruex"
```

The valid intervals are `[0,6)`, `[3,10)` and `[10,15)`. The last two touch without overlapping. The empty interval and the dangling byte are rejected. Expect six numbers in order.

| Measure | Result |
| --- | ---: |
| Accepted reservations | 3 |
| Rejected records | 2 |
| Occupied slots | 15 |
| Peak concurrent bookings | 2 |
| Requested slots, including overlaps | 18 |
| Charge in credits | 42 |

The program returns the charge. [Prices](prices.ruex) supplies two interchangeable providers. `graduated` charges three credits per slot for the first hour and two thereafter. Change the binding to `--provide Tariff=free` to set the charge to zero.

## What to review

* [Calendar](calendar.ruex) narrows two bytes to `Slot` and establishes the `Window` invariant before constructing a booking. Its `no_panic` duration helper uses the ordering to justify subtraction. Reversing that subtraction or accepting zero-length bookings fails checking.
* The opaque `Day` owns arrival and departure buffers. The caller transfers both with `tally(move day)`. A helper borrows the fields and sweeps 240 slots. If no bookings survived, the early return skips the sweep. Both paths release the buffers in reverse field order.
* [Billing](app.ruex) delegates two distinct capabilities for pricing and output. To introduce a billing bug, change `price(summary.busy)` to `price(summary.requested)` in a copy. Both static checks accept the program. The same example now costs 48 credits because the three overlapping slots are billed twice.
* [The independent reference](reference.py) counts each slot directly and prices the result with a different formula. It includes 36 boundary and generated files. An additional 256 files cover all byte pairs grouped by start time. Comparisons test aggregate results for each file. They do not prove the billing algorithm for arbitrary input.

## Find an overcharge

[The executable Rue specification](graduated.spec) increments a counter for every requested cell. The first booking in each cell incurs the charge. The specification owns one buffer and the application owns two. Verification checks both lifecycles and compares printed values and the return value.

```sh
example=design/examples/booking
python3 -m design verify --provide Tariff=graduated \
    --against "$example/graduated.spec" \
    "$example/prices.ruex" "$example/calendar.ruex" "$example/app.ruex"
```

With the Lean executables built, this checks all 341 streams of length zero through four over the alphabet `[0,12,13,241]`. The domain includes the first hour, the first slot beyond it, a boundary outside the service day and enough bytes to overlap two bookings. Verify the billing mutation above to see the first counterexample. Two identical requests `[0,12,0,12]` cost 36 credits together. The faulty program charges 60.
