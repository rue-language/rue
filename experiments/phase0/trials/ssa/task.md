# Independent design probe

A producer issued two different live read leases L and R on bytes 10 and
20 respectively, then closed. Dropping an already dropped lease refuses.
Recycling requires exactly zero remaining leases. A jump binds its arguments
simultaneously. Only one branch runs.

```text
entry(flag, L, R)
    if flag then jump finish(L,R) else jump finish(R,L)
finish(first, second)
    x = read(first)
    drop(first)
    drop(second)
    recycle()
    return x
```

The intended result is the left byte on true and the right byte on false.
A metaprogram can rewrite jump arguments. At the join each parameter may
independently be L or R according to a proposed summary. Is that sufficient?
Propose a small local check. Give a failing rewrite and, if possible, a
different dangerous edit that survives your check. If a metaprogram can
duplicate the code of finish, when can that be safe?

Answer from this prompt alone. No implementation access, retries or edits.
