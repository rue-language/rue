import PhaseZero.Flow
import PhaseZero.Trials
import PhaseZero.Ticket

/-! Falsifiers. Keep the bad rules executable so improvements to the
    checker can be compared against an independent operational semantics. -/
namespace PhaseZero.Challenges
open Storage

def impatient : Op → Rights → Option Rights
  | .stop, ⟨.device, false⟩ => some entry
  | a, s => rule a s

def premature : Program :=
  .seq (.one .start) (.seq (.one .stop) (.one (.put 0)))

theorem cancellation_gap :
    premature.check awake impatient entry = some entry ∧
    accepts premature = false ∧ Flow.acceptsAll premature = false := by decide

theorem cannot_write (p : Ptr) (f : Heap) (e : Env) (v : Result) :
    monitor p e premature (realize p f entry v) = none := by
  simp [monitor, premature, Block.eval, step, realize, entry, Access.pending, guard, failure]

def race : Env := ⟨fun _ => true, fun _ => some 255⟩

/-- The requested cancellation can still deliver the device's last byte.
    Clearing the byte after waiting is a *behavioral* obligation. -/
example : (execute race (.seq (.one .start) (.seq (.one .stop) (.one .wait)))
    ⟨0, 0, []⟩).byte = 255 ∧
    (execute race (Trials.repair 1) ⟨0, 0, []⟩).byte = 0 := by decide

example : accepts (.one (.div 0)) = false ∧
    accepts (.one (.div 255)) = true ∧
    accepts (.seq (.one .park) (.seq (.one .wake) (.one .wake))) = false ∧
    accepts (.seq (.one .start) (.one .stop)) = false := by decide

/-- Known false negative. Even the more precise checker rejects a loop
    whose body changes the invariant when the count is literally one. -/
def once : Program := .seq (.repeat 1 (.one .start)) (.one .wait)

theorem once_rejected : accepts once = false ∧ Flow.acceptsAll once = false := by decide

theorem once_runs (e : Env) (p : Ptr) (f : Heap) (apart : f p.address = none) (v : Result) :
    monitor p e once (realize p f entry v) = some (realize p f entry (execute e once v)) := by
  exact safe (.seq (.one .start) (.one .wait)) (by decide) p f apart e v

/-- Binding freshness to a physical slot rejects stale pulls even if the
    address immediately backs a second suspended frame. -/
def replayTest : Option (List Yielding.Event × Bool × List Yielding.Event) := do
  let key : Ptr := ⟨7, 0⟩
  let initial : Ticket.SlotState := ⟨7, singleton key 0, ⟨[10, 20]⟩⟩
  let keep := fun (_ : Nat) => true
  let first ← Ticket.advance keep initial key .pull
  let fresh ← first.ticket
  let stale := Ticket.advance keep first.state key .pull
  let second ← Ticket.advance keep first.state fresh .pull
  return (first.events, stale.isNone, second.events)

example : replayTest = some ([.give 10], true, [.give 20]) := by decide

/-- Mutant from the review. Silent flag reads used to be possible while
    parked, without affecting observations. Both safety gates now reject it. -/
def asleepPoll : Program :=
  .seq (.one .start) (.seq (.one .park)
    (.branch
      (.seq (.one .wake) (.seq (.one .stop) (.seq (.one .wait) (.one (.put 0)))))
      (.seq (.one .wake) (.seq (.one .wait) (.one (.div 2))))))

theorem silent_change (v : Result) (e : Env) (p : Ptr) (f : Heap) :
    accepts asleepPoll = false ∧ Flow.acceptsAll asleepPoll = false ∧
    monitor p e asleepPoll (realize p f entry v) = none ∧
    execute e asleepPoll v = execute e (Trials.author 1) v := by
  refine ⟨by decide, by decide, ?_, ?_⟩
  · simp [monitor, asleepPoll, Block.eval, step, poll, realize, entry, Access.pending, guard]
  · cases h : e.stop v.round <;>
      simp [execute, asleepPoll, Trials.author, Block.run, Block.iterate, exec, h]

/-- Conservative loss of correlation. Without a wait between two guard
    reads both see the same flag. Neither checker tracks that fact. -/
def correlated : Program :=
  .seq (.branch (.one .start) .skip) (.branch (.one .wait) .skip)

theorem correlation (p : Ptr) (f : Heap) (apart : f p.address = none) (e : Env) (v : Result) :
    accepts correlated = false ∧ Flow.acceptsAll correlated = false ∧
    monitor p e correlated (realize p f entry v) =
      some (realize p f entry (execute e correlated v)) := by
  refine ⟨by decide, by decide, ?_⟩
  have hw := safe (.seq (.one .start) (.one .wait)) (by decide) p f apart e v
  cases h : e.stop v.round <;>
    simp [monitor, execute, correlated, Block.eval, Block.run, step, exec,
      poll, realize, entry, Access.pending, guard, h] at hw ⊢
  exact hw

/-- Freshness alone cannot show how a name was obtained. This guessed
    generation works without consulting the result pointer of reuse. -/
def guessed : Option UInt8 := do
  let p : Ptr := ⟨1, 0⟩
  let vacant ← free (singleton p 0) p
  let (_, cells) ← reuse vacant 1 7
  read cells ⟨1, 1⟩

example : guessed = some 7 := by decide

/-- A fresh ticket cannot help if the caller can substitute the old payload.
    follow excludes this operation. SlotState by itself does not. -/
def forged : Option (List Nat) := do
  let p : Ptr := ⟨1, 0⟩
  let s : Ticket.SlotState := ⟨1, singleton p 0, ⟨[1, 2]⟩⟩
  let first ← Ticket.advance (· == 1) s p .pull
  let q ← first.ticket
  let next ← Ticket.advance (· == 1) {first.state with frame := s.frame} q .pull
  return (first.events ++ next.events).filterMap Yielding.Event.transferred

example : forged = some [1, 1] := by decide

end PhaseZero.Challenges
