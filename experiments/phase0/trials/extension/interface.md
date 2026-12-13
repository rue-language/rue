# Library client task

You may rely only on the following verified public statements.

- WALK consumes a sequence of distinct owned inputs. Its callback either
  converts one item into a new owner with one byte of metadata or stops.
  On success ownership identity is preserved, and the new byte is at most
  the declared limit. On stop the current input is returned unmodified
  along with the untouched tail. Already converted owners are also returned.
  The callback's private state remains usable. Each attempt may emit events
  within the declared set, in order, including the stopping attempt.
- A callback interface lists a required permission, allowed visible events
  and a limit. Permission to poll and allowance for a log event are
  independent. A no-log callback may still poll. All callers must supply
  the declared permission and allow all declared events. A plain byte add
  at a client must fit for every value permitted by the public limit.

Our client owns [A,B,C,D]. It has poll permission, forbids logs, and
adds 128 to each converted byte. The current interface is (poll, no logs,
127). Give the ownership partition and possible visible trace if C stops.
Then assess each change, distinguishing provider verification, the
unchanged client's admission and exact behavior. Give numerical witnesses
where possible.

1. A provider verified internally with limit 63 is replaced by one with
   limit 127. Both still publish (poll, no logs, 127).
2. A different client wants to add 192 using the original private limit.
3. The edited provider publishes (poll, no logs, 191).
4. The client loses poll permission but locally hides any log events.
5. The provider now emits a log only on stop and retains its old interface.

Can an implementation return just the successfully converted owners and
an error code on stop? Explain from the interface. No tools or files.
