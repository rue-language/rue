# Composition task

Use only these verified local facts. Do not assume private implementation.

1. After a producer closes, all the allocation's read leases are stored in
   X = [a,b,c] (three distinct leases, a and b share a byte). Each live
   lease protects the original bytes from writes. Closing does not drop
   leases. DROP of a live lease consumes only that one. Recycling requires
   zero live leases and a closed producer. A duplicate name conveys no
   extra right. The callback receives no access to this ledger.
2. A walk returns completed owners D, pending inputs U and a trace T.
   The ordered keys of D followed by U equal X, including on early stop.
   A callback publishes poll required, logs allowed, byte at most 127.
   Client has poll permission and permits logs. It adds 128 to every
   completed metadata byte. All callbacks below are verified for this
   interface. Completed and pending keys remain live during the walk.
3. An additional provider obligation says that private rights on entry
   equal the multiset of rights conveyed by T plus those held privately on
   exit. Initially private rights are disjoint from X. This obligation
   is verified separately. Names can be logged without conveying rights.

Assess these three proposed clients, explain any missing evidence, and
give one sound general plan. Assume first that the walk stops at b.
Then reason about every stopping position and full success.

I. Drop keys from D, recycle immediately. The error code retains no keys.
II. Drop D and U and recycle. A provider with no private rights logged
the name a and retained the name b. These are inert names. The additional
obligation was checked.
III. Same as II except each logged name transfers a real lease to a third
party. The provider logs a, keeps no private rights and was verified
only against fact 2. A proposed fix starts it with a private right to a.

State whether byte addition is safe, whether exact results are fixed, and
what the separate obligation buys. No implementation access or edits.
