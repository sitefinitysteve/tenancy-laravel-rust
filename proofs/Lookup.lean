import Std

namespace Lookup

-- One process. A name can be a key or a domain alias. Time is monotone and
-- generations do not wrap during a lookup. Each transition holds the map lock.
structure Hit where
  key : String
  id : String
  saved : Nat
  deriving DecidableEq

structure Cache where
  epoch : Nat
  entries : String → Option Hit

def read (s : Cache) (name : String) (now ttl : Nat) : Option Hit :=
  (s.entries name).filter fun hit => now - hit.saved < ttl

theorem fresh (s name now ttl hit) (found : read s name now ttl = some hit) :
    s.entries name = some hit ∧ now - hit.saved < ttl := by
  simpa [read] using found

theorem disabled (s name now) : read s name now 0 = none := by
  simp [read]

theorem neverRevived (s name hit ttl t u) (saved : s.entries name = some hit)
    (expired : ttl ≤ t - hit.saved) (later : t ≤ u) : read s name u ttl = none := by
  have out : ttl ≤ u - hit.saved := by omega
  simp [read, saved, out]

def forget (s : Cache) (remove : Hit → Bool) : Cache :=
  ⟨s.epoch + 1, fun n => (s.entries n).filter fun h => !remove h⟩

theorem forgetEveryAlias (s remove n hit) (saved : s.entries n = some hit)
    (matchesOwner : remove hit = true) :
    (forget s remove).entries n = none := by simp [forget, saved, matchesOwner]

theorem unrelated (s remove n hit) (saved : s.entries n = some hit)
    (keep : remove hit = false) :
    (forget s remove).entries n = some hit := by simp [forget, saved, keep]

-- Eligibility covers the nonzero lifetime and isolation-mode checks. Cleanup
-- can drop any subset of entries, including all of them at capacity.
def finish (s : Cache) (since : Nat) (eligible : Bool) (keep : String → Bool)
    (name : String) (hit : Hit) : Cache :=
  if eligible && s.epoch == since then
    ⟨s.epoch, fun n => if n = name then some hit else if keep n then s.entries n else none⟩
  else s

theorem noSubstitution (s since eligible keep name hit n other) (different : n ≠ name)
    (seen : (finish s since eligible keep name hit).entries n = some other) :
    s.entries n = some other := by
  unfold finish at seen
  split at seen
  · simp [different] at seen
    exact seen.2
  · exact seen

inductive Later : Cache → Cache → Prop where
  | refl (s) : Later s s
  | invalidate {s t} (prior : Later s t) (remove) : Later s (forget t remove)
  | complete {s t} (prior : Later s t) (since eligible keep name hit) :
      Later s (finish t since eligible keep name hit)

theorem epochMonotone (s t) (steps : Later s t) : s.epoch ≤ t.epoch := by
  induction steps with
  | refl => exact Nat.le_refl _
  | invalidate _ _ ih => exact Nat.le.step ih
  | complete _ _ _ _ _ _ ih => unfold finish; split <;> exact ih

-- Includes the case where a new owner has already populated the same alias.
theorem staleCompletionIsNoOp (start before after remove eligible keep name hit)
    (during : Later start before) (more : Later (forget before remove) after) :
    finish after start.epoch eligible keep name hit = after := by
  have le := epochMonotone _ _ during
  have lt : before.epoch + 1 ≤ after.epoch := epochMonotone _ _ more
  have changed : after.epoch ≠ start.epoch := by omega
  simp [finish, changed]

end Lookup

-- Two warmed subdomains lose their catalog rows. Only acme is explicitly
-- invalidated locally. With caching disabled neither name should answer.
def Lookup.examples : IO Unit := do
  let acme := Hit.mk "acme" "1" 0
  let globex := Hit.mk "globex" "2" 0
  for ttl in [0, 60] do
    let empty := Cache.mk 0 (fun _ => none)
    let a := finish empty 0 (ttl != 0) (fun _ => true) "acme" acme
    let both := finish a 0 (ttl != 0) (fun _ => true) "globex" globex
    let left := forget both (fun h => h.key == "acme")
    IO.println s!"{ttl} {(read left "acme" 1 ttl).isSome} {(read left "globex" 1 ttl).isSome}"
