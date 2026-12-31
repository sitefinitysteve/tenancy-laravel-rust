import Std

/- Model of scope::name_id and TenantStore::name. Names are sequences of ASCII
   codes with an arbitrary suffix. The installation and store are fixed. -/
namespace CacheNames

abbrev Bytes := List Nat

def ascii (s : String) : Bytes := s.toList.map Char.toNat

-- The ID alphabet excludes both the escape marker '=' and the separator ':'.
def encode : Bytes → Bytes
  | [] => []
  | x :: xs =>
    if 65 ≤ x ∧ x ≤ 90 then 61 :: (x + 32) :: encode xs
    else x :: encode xs

def decode : Bytes → Bytes
  | [] => []
  | 61 :: x :: xs => (x - 32) :: decode xs
  | x :: xs => x :: decode xs

theorem roundTrip (xs : Bytes) (safe : 61 ∉ xs) : decode (encode xs) = xs := by
  induction xs with
  | nil => rfl
  | cons x xs ih =>
    simp at safe
    rw [encode]
    split
    · simp [decode, ih safe.2]
    · rw [decode]
      · simp [ih safe.2]
      · intro _ _ heq _
        exact safe.1 heq.symm

theorem encodedField (sep : Nat) (low : sep < 65) (marker : sep ≠ 61)
    (xs : Bytes) (safe : sep ∉ xs) : sep ∉ encode xs := by
  induction xs with
  | nil => simp [encode]
  | cons x xs ih =>
    simp at safe
    rw [encode]
    split <;> simp [ih safe.2] <;> omega

-- The suffix can itself contain separators, owner tags and arbitrary logical keys.
theorem splitField (sep : Nat) (a b x y : Bytes) (ha : sep ∉ a) (hb : sep ∉ b)
    (h : a ++ sep :: x = b ++ sep :: y) : a = b ∧ x = y := by
  induction a generalizing b with
  | nil =>
    cases b <;> simp_all
  | cons u us ih =>
    cases b with
    | nil =>
      simp at ha h
      exact (ha.1 h.1.symm).elim
    | cons v vs =>
      simp at ha hb h
      obtain ⟨heads, tails⟩ := ih vs ha.2 hb.2 h.2
      exact ⟨by rw [h.1, heads], tails⟩

inductive Owner where
  | central
  | tenant (key id : Bytes)

def Valid : Owner → Prop
  | .central => True
  | .tenant key id => 58 ∉ key ∧ 58 ∉ id ∧ 61 ∉ id

def name (owner : Owner) (suffix : Bytes) : Bytes :=
  match owner with
  | .central => ascii "central:" ++ suffix
  | .tenant key id => ascii "tenant:" ++ (key ++ 58 :: (encode id ++ 58 :: suffix))

theorem separate (head : Bytes) (a b : Owner) (x y : Bytes) (ha : Valid a) (hb : Valid b)
    (same : head ++ name a x = head ++ name b y) : a = b ∧ x = y := by
  have h := List.append_cancel_left same
  cases a <;> cases b
  · exact ⟨rfl, List.append_cancel_left h⟩
  · simp [name, ascii] at h
  · simp [name, ascii] at h
  · rename_i k i l j
    obtain ⟨hk, hi, ei⟩ := ha
    obtain ⟨hl, hj, ej⟩ := hb
    simp only [name] at h
    obtain ⟨keys, rest⟩ := splitField 58 _ _ _ _ hk hl (List.append_cancel_left h)
    have field := encodedField 58 (by decide) (by decide)
    obtain ⟨ids, tail⟩ := splitField 58 _ _ _ _ (field i hi) (field j hj) rest
    have orig := congrArg decode ids
    rw [roundTrip i ei, roundTrip j ej] at orig
    exact ⟨by rw [keys, orig], tail⟩

-- A history is ordered newest first. Each pair records the physical name and
-- the value written there. A deletion can be represented by an empty value.
def read (key : Bytes) : List (Bytes × Bytes) → Option Bytes
  | [] => none
  | (k, v) :: older => if key = k then some v else read key older

theorem otherWrites (head : Bytes) (owner : Owner) (suffix : Bytes) (valid : Valid owner)
    (history : List (Bytes × Bytes)) (writes : List (Owner × Bytes × Bytes))
    (others : ∀ w ∈ writes, Valid w.1 ∧ w.1 ≠ owner) :
    read (head ++ name owner suffix)
      (writes.map (fun w => (head ++ name w.1 w.2.1, w.2.2)) ++ history) =
    read (head ++ name owner suffix) history := by
  induction writes with
  | nil => rfl
  | cons w ws ih =>
    obtain ⟨hw, different⟩ := others w (by simp)
    have distinct : head ++ name owner suffix ≠ head ++ name w.1 w.2.1 :=
      fun h => different (separate head _ _ _ _ valid hw h).1.symm
    simp only [List.map_cons, List.cons_append, read, ite_eq_right distinct]
    exact ih (fun v hv => others v (List.mem_cons_of_mem _ hv))

end CacheNames

open CacheNames

-- Concrete cases shared with the Rust test. Include every accepted ASCII ID
-- character, case changes, a reused key and a logical name containing colons.
def CacheNames.examples : IO Unit := do
  for (key, id) in [("", ""), ("acme", "AbC"), ("acme", "abc"), ("other", "AbC"),
      ("a-b_9", "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_")] do
    let owner := if key.isEmpty then Owner.central else Owner.tenant (ascii key) (ascii id)
    for kind in ["value", "lock"] do
      let logical := "central:tenant:acme:7"
      let physical := name owner (ascii (kind ++ ":" ++ logical))
      let text := String.ofList (physical.map Char.ofNat)
      IO.println s!"{key}\t{id}\t{kind}\t{logical}\t{text}"
