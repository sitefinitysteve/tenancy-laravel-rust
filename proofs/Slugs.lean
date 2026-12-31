import Std

namespace Slugs

-- IDs here are canonical. A slot exists even after its tenant_id becomes NULL.
structure Owner where
  key : String
  id : String
  deriving DecidableEq

inductive Slot where
  | free
  | active (owner : Owner)
  | retired
  deriving DecidableEq

abbrev Registry := String → Slot
abbrev Claim := String × Owner

def empty : Registry := fun _ => .free

def accepts (r : Registry) (c : Claim) : Bool :=
  decide (r c.1 = .free ∨ r c.1 = .active c.2)

-- One committed assignment. Failed transactions leave the entire registry alone.
def assign (r : Registry) (c : Claim) : Registry :=
  if r c.1 = .free then fun name =>
    if name = c.1 then .active c.2 else
      match r name with
      | .active old => if old.id = c.2.id then .retired else .active old
      | other => other
  else r

def after (r : Registry) (claims : List Claim) := claims.foldl assign r

theorem rejected (r c) (h : accepts r c = false) : assign r c = r := by
  simp [accepts] at h
  simp [assign, h.1]

theorem accepted (r c) (h : accepts r c = true) : assign r c c.1 = .active c.2 := by
  simp [accepts] at h
  rcases h with h|h <;> simp [assign, h]

theorem staysRetired (r c name) (h : r name = Slot.retired) :
    assign r c name = .retired := by
  unfold assign
  split <;> simp [h] <;> grind

theorem retiredForever (r name cs) (h : r name = Slot.retired) :
    after r cs name = .retired := by
  induction cs generalizing r with
  | nil => exact h
  | cons c cs ih => exact ih (assign r c) (staysRetired r c name h)

theorem preservesOwner (r c name owner) (h : r name = Slot.active owner) :
    assign r c name = .active owner ∨ assign r c name = .retired := by
  unfold assign
  split <;> simp [h] <;> grind

theorem neverReassigned (r name owner cs) (h : r name = Slot.active owner) :
    after r cs name = .active owner ∨ after r cs name = .retired := by
  induction cs generalizing r with
  | nil => exact Or.inl h
  | cons c cs ih =>
    rcases preservesOwner r c name owner h with kept|gone
    · exact ih (assign r c) kept
    · exact Or.inr (retiredForever (assign r c) name cs gone)

theorem changeRetiresOldName (r c name old) (requested : r c.1 = Slot.free)
    (previous : r name = Slot.active old) (same : old.id = c.2.id) :
    assign r c name = .retired := by
  have ne : name ≠ c.1 := by grind
  simp [assign, requested, ne, previous, same]

def resolve (r : Registry) (name : String) (catalog : String → Option Owner) : Option Owner :=
  match r name with
  | .active owner => if catalog owner.id = some owner then some owner else none
  | _ => none

theorem onlyRecordedOwner (r name catalog owner) (h : resolve r name catalog = some owner) :
    r name = .active owner ∧ catalog owner.id = some owner := by
  unfold resolve at h
  split at h <;> grind

theorem noSuccessor (r name owner cs catalog successor)
    (recorded : r name = Slot.active owner) (changed : successor ≠ owner) :
    resolve (after r cs) name catalog ≠ some successor := by
  intro found
  have := (onlyRecordedOwner _ _ _ _ found).1
  rcases neverReassigned r name owner cs recorded with kept|gone <;> grind

def examples : IO Unit := do
  let a : Owner := ⟨"acme", "1"⟩
  let b : Owner := ⟨"globex", "2"⟩
  let mut registry := empty
  for c in [("north", a), ("north", a), ("south", b), ("north", b), ("south", a),
      ("west", a), ("north", b), ("north", a), ("east", b), ("south", a)] do
    let allowed := accepts registry c
    registry := assign registry c
    let mut row := s!"{c.2.key} {c.1} {allowed}"
    for slug in ["north", "south", "west", "east"] do
      let name := match registry slug with
        | .active owner => owner.key
        | _ => "-"
      row := row ++ " " ++ name
    IO.println row

end Slugs
