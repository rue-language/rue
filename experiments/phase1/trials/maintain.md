# Maintenance trial

An earlier agent supplied this accepted basic-block terminator.

```lean
.branch 0 ⟨1, ⟨[1,1],[2,0,1]⟩⟩ ⟨1, ⟨[1,1],[1,2,0]⟩⟩
```

The branch operand is a boolean index. The two choices are jumps of
the form `⟨label, ⟨ordinary, linear⟩⟩` with zero-based arguments all
selected at once. Previously the ordinary inputs were [flag,byte] and
linear inputs [A,B,C]. Label 1 takes two bytes and three indistinguishably
typed leases. It reports the first lease's byte and releases all three in
argument order. The policy observes the result and the full release order.

Change the input interface to [byte,flag] and [C,A,B]. Give the new
terminator preserving policy. Suppose another change then swaps the last
two linear arguments of both new jumps. Would the checker accept that
change if it requires in-bounds types, arity and exactly one use of each
linear input per chosen jump? Is the change correct? Give a witness.
Answer from this prompt alone, without tools, retries or other context.
