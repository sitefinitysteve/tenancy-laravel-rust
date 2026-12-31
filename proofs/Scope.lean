import CacheNames

open CacheNames
namespace Scope

-- Each hidden field can be missing, malformed, or text. No context and a
-- mismatched connection are represented by the outer "connected" check.
inductive Field where
  | missing | malformed | text (value : Bytes)

inductive Payload where
  | invalid | empty | named (key id : Bytes)

def parse : Field → Field → Payload
  | .missing, .missing => .empty
  | .text k, .text i => .named k i
  | _, _ => .invalid

theorem onlyAbsentIsCentral (k i : Field) :
    parse k i = .empty ↔ k = .missing ∧ i = .missing := by cases k <;> cases i <;> simp [parse]

theorem bothFieldsRequired (k i : Field) (key id : Bytes) :
    parse k i = .named key id ↔ k = .text key ∧ i = .text id := by
  cases k <;> cases i <;> simp [parse]

-- `sameId` is the ID comparison for the bound model. The writer lookup is
-- supplied by the application. Neither can turn an invalid payload into work.
def dispatch (required : Bool) (lookup : Bytes → Option Bytes)
    (sameId : Bytes → Bytes → Bool) : Payload → Option Owner
  | .invalid => none
  | .empty => if required then none else some .central
  | .named k i => do
      let current ← lookup k
      if sameId i current then some (.tenant k current) else none

theorem requiredNeverCentral (lookup sameId p) :
    dispatch true lookup sameId p ≠ some .central := by
  cases p with
  | named k i => cases h : lookup k <;> simp [dispatch, h] <;> split <;> simp
  | _ => simp [dispatch]

theorem namedJob (required lookup sameId k i o) :
    dispatch required lookup sameId (.named k i) = some o ↔
      ∃ j, lookup k = some j ∧ sameId i j = true ∧ o = .tenant k j := by
  cases h : lookup k <;> simp [dispatch, h]
  exact fun _ => eq_comm

theorem noSuccessor (required lookup sameId k i)
    (changed : ∀ j, lookup k = some j → sameId i j = false) :
    dispatch required lookup sameId (.named k i) = none := by
  cases h : lookup k with
  | none => simp [dispatch, h]
  | some j => simp [dispatch, h, changed j h]

-- Central is an unbound context on the central connection. For a tenant,
-- connected means its own connection is selected. A missing context, strict
-- unscoped work and a wrong connection all supply false.
def select (connected nameable : Bool) (sameId : Bytes → Bytes → Bool)
    (bound : Owner) (p : Payload) : Option Owner :=
  if !connected then none else
  match bound, p with
  | .central, .empty => some .central
  | .tenant k i, .empty => if nameable then some (.tenant k i) else none
  | .tenant k i, .named l j =>
      if nameable && k == l && sameId j i then some (.tenant k i) else none
  | _, _ => none

theorem grantsOnlyBound (connected valid sameId bound p o)
    (granted : select connected valid sameId bound p = some o) :
    connected = true ∧ o = bound := by
  cases connected <;> cases bound <;> cases p <;> simp [select] at * <;>
    grind

theorem centralCache (c v m b p) :
    select c v m b p = some .central ↔ c = true ∧ b = .central ∧ p = .empty := by
  cases c <;> cases b <;> cases p <;> simp [select] <;> split <;> simp

theorem namedCache (c v m k i l j o)
    (granted : select c v m (.tenant k i) (.named l j) = some o) :
    v = true ∧ k = l ∧ m j i = true := by
  cases c <;> simp [select] at granted
  grind

-- Kept checks before each poll, including the one after a suspension.
deriving instance DecidableEq for CacheNames.Owner

def permits (start : Owner) : List (Option Owner) → Bool
  | [] => true
  | o :: rest => decide (o = some start) && permits start rest

theorem everyPoll (start polls) :
    permits start polls = true ↔ ∀ p ∈ polls, p = some start := by
  induction polls with
  | nil => simp [permits]
  | cons p ps ih => simp [permits, ih]

theorem cannotResumeElsewhere (start polls p)
    (seen : p ∈ polls) (changed : p ≠ some start) : permits start polls = false := by
  exact Bool.eq_false_iff.mpr (fun ok => changed ((everyPoll start polls).mp ok p seen))

-- Exhaust all combinations of absent, non-text, acme and globex fields.
def field : Nat → Field
  | 0 => .missing
  | 1 => .malformed
  | 2 => .text [2]
  | _ => .text [3]

def result : Option Owner → String
  | none => "deny"
  | some .central => "central"
  | some (.tenant k _) => if k == [2] then "acme" else "globex"

def examples : IO Unit := do
  for k in [:4] do
    for i in [:4] do
      let p := parse (field k) (field i)
      let job := fun required => result (dispatch required some (· == ·) p)
      let cache := fun b => result (select true true (· == ·) b p)
      IO.println s!"{k} {i} {job false} {job true} {cache .central} {cache (.tenant [2] [2])}"

end Scope

namespace Scope

-- A poll allowed by Kept must be on the original binding, even after any
-- number of successful polls and regardless of what the current work carries.
theorem polledOnOriginalBinding (start polls c v m b p)
    (ok : permits start polls = true) (step : select c v m b p ∈ polls) :
    c = true ∧ start = b :=
  grantsOnlyBound _ _ _ _ _ _ ((everyPoll start polls).mp ok _ step)

end Scope
