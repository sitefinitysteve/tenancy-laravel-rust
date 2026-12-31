import Std

namespace Rows

-- One table protected by belongs_to_tenant, under an ordinary non-bypass role.
-- An absent setting (SQL NULL) never makes the equality predicate true.
structure Row where
  tenant : String
  value : String
  deriving DecidableEq

def visible (setting : Option String) (row : Row) : Bool :=
  setting == some row.tenant

def view (setting : Option String) (table : List Row) := table.filter (visible setting)

theorem absent (table) : view none table = [] := by
  induction table with
  | nil => rfl
  | cons r rs ih => simp [view, visible] at *

theorem ownRows (s table r) (seen : r ∈ view s table) : s = some r.tenant := by
  simpa [visible] using (List.mem_filter.mp seen).2

-- PostgreSQL applies USING to the old row and, for this ALL policy, also
-- applies it as WITH CHECK to the new row. An update requires both.
def canUpdate (s : Option String) (old new : Row) := visible s old && visible s new

theorem cannotReassign (s old new) (ok : canUpdate s old new = true) :
    old.tenant = new.tenant := by
  simp [canUpdate, visible] at ok
  grind

-- A successful single-row mutation replaces a contiguous fragment (possibly
-- empty) with another. Both fragments must belong entirely to the actor.
inductive Change (other : String) : List Row → List Row → Prop where
  | replace (pre old new post : List Row) (actor : String)
      (different : actor ≠ other)
      (usingOld : ∀ r ∈ old, visible (some actor) r = true)
      (checkNew : ∀ r ∈ new, visible (some actor) r = true) :
      Change other (pre ++ old ++ post) (pre ++ new ++ post)

theorem invisible (actor other : String) (fragment : List Row) (different : actor ≠ other)
    (owned : ∀ r ∈ fragment, visible (some actor) r = true) :
    view (some other) fragment = [] := by
  apply List.eq_nil_iff_forall_not_mem.mpr
  intro r hr
  have h := owned r (List.mem_filter.mp hr).1
  have seen := ownRows _ _ _ hr
  simp [visible] at h seen
  exact different (h.trans seen.symm)

theorem unchanged (other a b) (step : Change other a b) :
    view (some other) a = view (some other) b := by
  cases step with
  | replace pre old new post actor diff before after =>
    have left := invisible _ _ _ diff before
    have right := invisible _ _ _ diff after
    simp only [view, List.filter_append] at *
    rw [left, right]

-- Any finite sequence of successful changes by any number of other tenants.
inductive History (other : String) : List Row → List Row → Prop where
  | start (t) : History other t t
  | next {a b c} : History other a b → Change other b c → History other a c

theorem otherTenantsPreserveView (other a b) (steps : History other a b) :
    view (some other) a = view (some other) b := by
  induction steps with
  | start => rfl
  | next _ step ih => exact ih.trans (unchanged _ _ _ step)

def examples : IO Unit := do
  for s in [none, some "acme", some "globex"] do
    for key in ["acme", "globex"] do
      let row := Row.mk key "value"
      let moved := Row.mk (if key == "acme" then "globex" else "acme") "value"
      IO.println s!"{s.getD "central"} {key} {visible s row} {canUpdate s row moved}"

end Rows
