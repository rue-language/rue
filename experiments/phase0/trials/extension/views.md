# Stored token, client task

Use only these rules. One live allocation A has bytes [10,20,30,40].
A parser cursor starts at 0. TAKE n returns an independent read lease
on the next n bytes and advances. DUP lease issues a new lease on the
same range. Copying a name alone gives no additional lease. DROP ends
exactly the supplied lease. CLOSE discards the cursor. A live lease admits
READ lease i with a relative in-range index. WRITE absoluteIndex value is
allowed only outside all leased ranges. RECYCLE after CLOSE with no leases
replaces the entire allocation at the same address with [7,8,9,10] under
a new identity. Invalid operations refuse without changing anything.

1. Give a trace starting with TAKE 2. Pass its result to two independent
clients, advance once more with TAKE 1, close the parser, release the
second token and the first client, mutate index 2 to 99, then read
relative index 1 through the remaining client. Show the earliest point
where index 1 can be written. Finish with recycle and try a stale read.
2. A proposed shortcut keeps only (allocation identity, offset, length)
and a separate owner right to read. WRITE ignores outstanding tokens.
Find a shortest distinguishing observation for a successful read of a
changed byte, without recycling. Which guarantee survives?
3. Does retaining one lease per client buy anything over giving both the
same lease name if each can independently end its lease? Give a witness.

Return concise answers. No files or tools.
