# Blind review of a constructor library

A constructor reserves a buffer for n owners. Each call emits zero or
more effects and either yields one distinct owner or stops (error or
cancellation). We promise to keep all effects through the first stopping
call, preserve its reason, clean up the initialized prefix in reverse order,
free the reservation exactly once, and skip all later calls. On full
success, hand off the owners in order to a filtering generator. A pull
takes the next matching owner, releasing skipped owners in forward order.
No more pulls means cancel and release the remaining owners in forward
order. The reservation must be freed after generator termination.

A vendor replaced failure cleanup with a loop visiting every initialized
slot in increasing order, then freeing. The vendor reports success on
zero-length buffers, full success and cancellation after the first slot,
plus zero leaks. Can we substitute this library? Give the smallest
distinguishing script and both ordered traces, with owners 1,2,... and no
call effects. Then predict the successful trace for owners 1,2,3,4 if the
client pulls once and wants only even identities. Include the final release
of reservation. No tools beyond reading this task or retries.
