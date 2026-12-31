import Namespaces

open CacheNames
namespace StoreNames

-- TenantStore escapes '%' as '%25' before escaping ':' as '%3A'.
def escape : Bytes → Bytes
  | [] => []
  | c :: rest =>
    if c = 37 then 37 :: 50 :: 53 :: escape rest
    else if c = 58 then 37 :: 51 :: 65 :: escape rest
    else c :: escape rest

def unescape : Bytes → Bytes
  | [] => []
  | 37 :: 50 :: 53 :: rest => 37 :: unescape rest
  | 37 :: 51 :: 65 :: rest => 58 :: unescape rest
  | c :: rest => c :: unescape rest

theorem recover (xs : Bytes) : unescape (escape xs) = xs := by
  induction xs with
  | nil => rfl
  | cons c xs ih =>
    rw [escape]
    split
    · subst c; simp [unescape, ih]
    split
    · subst c; simp [unescape, ih]
    · rw [unescape]
      · simp [ih]
      all_goals grind

theorem escaped (xs : Bytes) : 58 ∉ escape xs := by
  induction xs with
  | nil => simp [escape]
  | cons c xs ih =>
    rw [escape]
    split
    · simp [ih]
    · split <;> simp_all [eq_comm]

def pack (app store tail : Bytes) :=
  escape app ++ 58 :: (escape store ++ 58 :: tail)

theorem splitStore (a s x b t y) (eq : pack a s x = pack b t y) :
    a = b ∧ s = t ∧ x = y := by
  have app := splitField 58 _ _ _ _ (escaped a) (escaped b) eq
  have store := splitField 58 _ _ _ _ (escaped s) (escaped t) app.2
  have decodeApp := congrArg unescape app.1
  have decodeStore := congrArg unescape store.1
  rw [recover, recover] at decodeApp decodeStore
  exact ⟨decodeApp, decodeStore, store.2⟩

-- No restriction on either store name or application prefix, even if one
-- contains text that looks like an escape sequence or a tenant's name.
theorem fullSeparation (a s b t x y) (first second : Owner)
    (ha : Valid first) (hb : Valid second)
    (eq : pack a s (name first x) = pack b t (name second y)) :
    a = b ∧ s = t ∧ first = second ∧ x = y := by
  obtain ⟨apps, stores, tail⟩ := splitStore _ _ _ _ _ _ eq
  exact ⟨apps, stores, separate [] _ _ _ _ ha hb tail⟩

def examples : IO Unit := do
  for app in ["app", "app:", "app%3A", "app:tenant", "%:%%"] do
    for store in ["tenant-memory", "tenant:memory", "tenant%3Amemory"] do
      let encoded := pack (ascii app) (ascii store) []
      IO.println s!"{app}\t{store}\t{Namespaces.text encoded}"

end StoreNames
