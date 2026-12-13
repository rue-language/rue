# Control protocol task

Initially worker W runs jobs 7 and 8, epoch zero. A request names an
authenticated actor and (job, epoch). Every accepted nonterminal request
advances that job's epoch by one. A rejected request changes nothing.
Each request is atomic. The current worker may call a worker (push the
caller), return (pop the saved caller), send to a shared FIFO or finish
with an empty call stack. Only claimants A and B may claim, and only the
queue head. Claiming gives sole control to reply with a bit, to poll a
device for that bit or to cancel. Poll is available only to B. A reply
resumes the suspended worker with its saved call stack. Cancel and finish
are terminal and release the entire job once.

W calls X in job 7, X sends job 7, W sends job 8. A and B concurrently
claim job 7 with its current key.
1. Give one legal schedule where A wins. Include an attempted out-of-order
claim before the race, an unauthorized poll, a successful reply, an
attempted early finish, a return and a valid finish. Include epochs,
identify refusals and account for both jobs.
2. Find an attack on removing epoch comparisons even when actor, job,
queue position and current role are still checked. Exhibit a stale request
succeeding after control cycles through the same role. One job is enough.
3. Is exactly one eventual release of every job guaranteed? Explain.
No tools or edits.
