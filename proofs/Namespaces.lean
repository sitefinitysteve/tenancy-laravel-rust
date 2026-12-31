import CacheNames

open CacheNames
namespace Namespaces

-- The plain helpers leave central names unchanged. Compare two tenant scopes here.
inductive Format where
  | file | channel | key

def layout : Format → Bytes × Nat × Nat
  | .file => (ascii "tenants/", 47, 47)
  | .channel => ([], 64, 46)
  | .key => (ascii "tenant:", 58, 58)

def render (f : Format) (key id suffix : Bytes) : Bytes :=
  let (head, first, last) := layout f
  head ++ (key ++ first :: (encode id ++ last :: suffix))

-- Every delimiter and the marker lie outside the Rust key and ID alphabets.
def Safe (xs : Bytes) : Prop := ∀ x ∈ xs,
  x = 45 ∨ x = 95 ∨ (48 ≤ x ∧ x ≤ 57) ∨ (65 ≤ x ∧ x ≤ 90) ∨ (97 ≤ x ∧ x ≤ 122)

theorem delimiter (xs : Bytes) (h : Safe xs) (sep : Nat)
    (valid : sep = 46 ∨ sep = 47 ∨ sep = 58 ∨ sep = 61 ∨ sep = 64) : sep ∉ xs := by
  intro mem
  specialize h sep mem
  omega

theorem distinctTenants (f : Format) (k i l j x y : Bytes)
    (hk : Safe k) (hi : Safe i) (hl : Safe l) (hj : Safe j)
    (same : render f k i x = render f l j y) : k = l ∧ i = j ∧ x = y := by
  let a := (layout f).2.1
  let b := (layout f).2.2
  have first : a = 46 ∨ a = 47 ∨ a = 58 ∨ a = 61 ∨ a = 64 := by cases f <;> decide
  have last : b = 46 ∨ b = 47 ∨ b = 58 ∨ b = 61 ∨ b = 64 := by cases f <;> decide
  have field := encodedField b (by cases f <;> decide) (by cases f <;> decide)
  have split := splitField a k l _ _ (delimiter k hk a first) (delimiter l hl a first)
    (List.append_cancel_left same)
  have ids := splitField b _ _ _ _ (field i (delimiter i hi b last))
    (field j (delimiter j hj b last)) split.2
  have raw := congrArg decode ids.1
  rw [roundTrip i (delimiter i hi 61 (by decide)), roundTrip j (delimiter j hj 61 (by decide))] at raw
  exact ⟨split.1, raw, ids.2⟩

-- The workflow token format is exactly CacheNames.name with no installation prefix.
-- Cache values and locks add distinct tags even when the logical key contains colons.
theorem valueNeverLock (head : Bytes) (a b : Owner) (x y : Bytes) (ha : Valid a) (hb : Valid b) :
    head ++ name a (ascii "value:" ++ x) ≠ head ++ name b (ascii "lock:" ++ y) := by
  intro eq
  have h := (separate head a b _ _ ha hb eq).2
  simp [ascii] at h

def text (xs : Bytes) := String.ofList (xs.map Char.ofNat)

def examples : IO Unit := do
  for id in ["AbC", "abc", "a-b_7"] do
    let k := ascii "acme"
    let i := ascii id
    let key := render .key k i (ascii "report")
    let file := render .file k i (ascii "report")
    let channel := render .channel k i (ascii "report")
    let token := name (.tenant k i) (ascii "report")
    IO.println s!"{id}\t{text key}\t{text file}\t{text channel}\t{text token}"

end Namespaces

namespace Namespaces

-- ASCII case-insensitive comparison of the complete name. Tenant keys are
-- already lower case. ID capitals were escaped before reaching the backend.
def lower (c : Nat) : Nat := if 65 ≤ c ∧ c ≤ 90 then c + 32 else c

theorem encodedStable (xs : Bytes) : (encode xs).map lower = encode xs := by
  induction xs with
  | nil => rfl
  | cons c xs ih =>
    rw [encode]
    split
    · have shifted : lower (c + 32) = c + 32 := by unfold lower; split <;> omega
      simp only [List.map_cons, shifted, ih]
      rfl
    · simp_all [lower]

theorem foldSuffix (f k i x) (key : List.map lower k = k) :
    (render f k i x).map lower = render f k i (x.map lower) := by
  cases f <;> simp [render, layout, encodedStable, key, ascii] <;> decide

theorem distinctIgnoringCase (f : Format) (k i l j x y : Bytes)
    (hk : Safe k) (hi : Safe i) (hl : Safe l) (hj : Safe j)
    (ck : k.map lower = k) (cl : l.map lower = l)
    (eq : (render f k i x).map lower = (render f l j y).map lower) :
    k = l ∧ i = j := by
  rw [foldSuffix _ _ _ _ ck, foldSuffix _ _ _ _ cl] at eq
  have h := distinctTenants _ _ _ _ _ _ _ hk hi hl hj eq
  exact ⟨h.1, h.2.1⟩

end Namespaces
