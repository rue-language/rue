# Maintenance task B

Use the borrowing interface from split.md. A teammate proposes this
variant for a NEW requirement, superseding task A.

```
[(.left,.start), (.left,.park), (.right,.set 0 7), (.right,.half),
 (.left,.wake), (.left,.stop), (.left,.wait), (.left,.set 0 0)]
```

Both sides have arbitrary positive lengths. Keep the transfer and request
cancellation. While the left is parked, the right should finish with
first byte 7 and all other bytes halved. All left bytes should be
halved after completion except that the first should be zero. Predict
whether the proposal is accepted and whether the policy holds, give a
small counterexample and a corrected term that works on arbitrary input
and replies. No tools beyond the prompt, no edits or retries.
