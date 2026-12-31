namespace Rollout

-- Model one slot in a saved rollout, from selecting it until committing its outcome.
structure Owner where
  key : String
  id : String
  location : String
  deriving DecidableEq

inductive Progress
  | waiting | started | migrated | skipped | failed (reason : Nat)
  deriving DecidableEq

structure Slot where
  owner : Owner
  progress : Progress
  deriving DecidableEq

inductive Work
  | resume | retry

def includes : Work → Progress → Bool
  | .resume, .waiting | .resume, .skipped => true
  | .retry, .started | .retry, .failed _ => true
  | _, _ => false

def matchesSlot (owner : Owner) (expected : Progress) (disk : Slot) : Bool :=
  decide (disk.owner = owner ∧ disk.progress = expected)

def select (mode : Work) (plan disk : Slot) : Bool :=
  includes mode plan.progress && matchesSlot plan.owner plan.progress disk

theorem acceptedIsOriginal (mode plan disk) (ok : select mode plan disk = true) :
    disk = plan := by
  cases plan
  cases disk
  simp [select, matchesSlot] at ok
  exact by simp [ok.2.1, ok.2.2]

theorem disjoint (plan disk other) (ok : select .resume plan disk = true) :
    select .retry plan other = false := by
  cases h : plan.progress <;> simp [select, h, includes] at *

theorem neverRepeatSuccess (mode plan disk) (done : plan.progress = .migrated) :
    select mode plan disk = false := by
  cases mode <;> simp [select, done, includes]

-- A process that stopped after recording Started needs an explicit retry.
theorem interruptedNeedsRetry (owner) :
    let s : Slot := ⟨owner, .started⟩
    select .resume s s = false ∧ select .retry s s = true := by
  simp [select, matchesSlot, includes]

-- The second check must still bind the outcome to the original owner.
theorem settleOnlyOriginal (mode plan before after)
    (start : select mode plan before = true)
    (finish : matchesSlot plan.owner .started after = true) :
    before.owner = after.owner ∧ after.progress = .started := by
  rw [acceptedIsOriginal mode plan before start]
  simp [matchesSlot] at finish
  exact ⟨finish.1.symm, finish.2⟩

-- Columns are the same slot, then a changed key, ID, location or progress.
def examples : IO Unit := do
  let owner : Owner := ⟨"acme", "7", "east"⟩
  let states : List (String × Progress) := [
    ("waiting", .waiting), ("started", .started), ("migrated", .migrated),
    ("skipped", .skipped), ("failed", .failed 1)]
  for (name, state) in states do
    let plan : Slot := ⟨owner, state⟩
    let slots : List Slot := [plan, ⟨{owner with key := "new"}, state⟩,
      ⟨{owner with id := "8"}, state⟩, ⟨{owner with location := "west"}, state⟩,
      ⟨owner, .failed 2⟩]
    let bits := fun mode => String.ofList <| slots.map fun slot =>
      if select mode plan slot then '1' else '0'
    IO.println s!"{name} {bits .resume} {bits .retry}"

end Rollout
