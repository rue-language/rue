# Independent maintenance trial

Using only interface.md, review this proposal for a polling helper. It must
return the last non-cancelled reply divided by two, using zero when a reply
is absent or the round is cancelled. Every round supersedes the previous
one. With zero rounds it preserves the entry byte. It must start exactly
once per round, park and wake during I/O, request stop exactly if flagged
and wait for completion. The observation policy permits one extra zeroing
store before each start. The proposed implementation is

```
.repeat n
  (.seq (.one .start)
  (.seq (.one .park)
  (.seq (.one .wake)
    (.branch
      (.seq (.one .stop) (.seq (.one .wait) (.one (.put 0))))
      (.seq (.one .wait) (.one (.div 2)))))))
```

Predict whether the checker should accept, whether the policy holds, give
a minimal failing input if any, and submit a corrected term. Give a reason
why your correction works for all n. No tools, other files or retries.
