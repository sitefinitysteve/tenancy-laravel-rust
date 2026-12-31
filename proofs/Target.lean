import Scope

open CacheNames
namespace Target

def upper (c : Nat) := if 97 ≤ c ∧ c ≤ 122 then c - 32 else c

def ulid (s : Bytes) : Bool :=
  s.length == 26 && (s.head?.any fun c => 48 ≤ c && c ≤ 55) &&
    s.all fun c => (ascii "0123456789ABCDEFGHJKMNPQRSTVWXYZ").contains (upper c)

def sameId (typed : Bool) (a b : Bytes) : Bool :=
  a == b || (typed && ulid a && ulid b && a.map upper == b.map upper)

theorem textIsExact (a b) : sameId false a b = true ↔ a = b := by simp [sameId]

theorem caseException (typed a b) (different : a ≠ b) (ok : sameId typed a b = true) :
    typed = true ∧ ulid a = true ∧ ulid b = true ∧ a.map upper = b.map upper := by
  simp [sameId, different] at ok
  exact ⟨ok.1.1.1, ok.1.1.2, ok.1.2, ok.2⟩

-- Repeated checks, even with different letter cases, cannot walk across identities.
theorem transitive (typed a b c) (ab : sameId typed a b = true) (bc : sameId typed b c = true) :
    sameId typed a c = true := by
  simp [sameId] at *
  grind

-- Model the index as a map from a key to its first record. Only valid ULIDs
-- enter the folded map. An ordinary text ID always uses the exact map.
def firstBy (key : Bytes → Option Bytes) (ids : List Bytes) : Bytes → Option Bytes :=
  ids.foldr (fun id rest query => if key id = some query then some id else rest query)
    (fun _ => none)

def folded (id : Bytes) : Option Bytes :=
  if ulid id then some (id.map upper) else none

def indexedFirst (typed : Bool) (ids : List Bytes) (id : Bytes) :=
  if typed && ulid id then firstBy folded ids (id.map upper) else firstBy some ids id

theorem firstTeardownUnchanged (typed ids id) :
    indexedFirst typed ids id = ids.find? (fun row => sameId typed row id) := by
  induction ids with
  | nil => simp [indexedFirst, firstBy]
  | cons row rest ih =>
    rw [List.find?_cons, ← ih]
    by_cases eq : row = id
    · subst row
      simp [indexedFirst, firstBy, folded, sameId]
      grind
    · have ne : (row == id) = false := by simp [eq]
      cases typed <;> cases hr : ulid row <;> cases hi : ulid id <;>
        simp [indexedFirst, firstBy, folded, sameId, hr, hi, ne, eq] <;> grind

-- The reverse query identifies teardown records with no remaining catalog row.
-- Only current rows whose model uses a ULID supply a folded key.
def present (rows : List (Bytes × Bool)) (id : Bytes) : Prop :=
  id ∈ rows.map Prod.fst ∨
    (ulid id = true ∧ id.map upper ∈ rows.filterMap fun (row, typed) =>
      if typed then folded row else none)

theorem reverseLookupUnchanged (rows id) :
    present rows id ↔ ∃ row ∈ rows, sameId row.2 id row.1 = true := by
  induction rows with
  | nil => simp [present]
  | cons row rest ih =>
    obtain ⟨key, typed⟩ := row
    simp [present, sameId, folded] at *
    cases typed <;> cases hk : ulid key <;> simp <;> grind

structure Entry where
  key : Bytes
  id : Bytes
  isolation : Nat
  database : Option Bytes
  server : Option Bytes

def sameTarget (typed : Bool) (a b : Entry) : Bool :=
  sameId typed a.id b.id && a.key == b.key && a.isolation == b.isolation &&
    a.database == b.database && a.server == b.server

theorem unchanged (typed a b) (ok : sameTarget typed a b = true) :
    a.key = b.key ∧ a.isolation = b.isolation ∧ a.database = b.database ∧
    a.server = b.server ∧ sameId typed a.id b.id = true := by
  simp [sameTarget] at ok
  grind

-- Post-wait tenant checks in bound_carried. A missing second read refuses work.
-- Both admission checks are inputs, not a model of SQL or of the writer.
def resumeWork (typed : Bool) (recorded : Bytes) (before : Entry) (latest : Option Entry)
    (live ready : Bool) : Option Entry := do
  let current ← latest
  if sameId typed recorded before.id && sameId typed recorded current.id &&
     sameTarget typed before current && live && ready then some current else none

theorem admitted (typed recorded before latest live ready actual)
    (ok : resumeWork typed recorded before latest live ready = some actual) :
    latest = some actual ∧ live = true ∧ ready = true ∧
    sameId typed recorded actual.id = true ∧ sameTarget typed before actual = true := by
  cases latest <;> simp [resumeWork] at *
  grind

theorem staleTextJob (recorded before current live ready)
    (reused : recorded ≠ current.id) :
    resumeWork false recorded before (some current) live ready = none := by
  simp [resumeWork, sameId, reused]

-- One column per combination of changed key, isolation, database and server.
-- A row supplies the fifth comparison, the original and current primary keys.
def sample (id : String) (mask : Nat) : Entry :=
  ⟨if mask.testBit 0 then [2] else [1], ascii id,
   if mask.testBit 1 then 2 else 1, if mask.testBit 2 then some [3] else none,
   if mask.testBit 3 then some [4] else none⟩

def examples : IO Unit := do
  let lower := "01jd6qz3k8q4a5b6c7d8e9f0gh"
  for (a, b) in [("7", "7"), ("7", "8"), ("AbC", "abc"), (lower, lower.toUpper),
      (lower, "01jd6qz3k8q4a5b6c7d8e9f0gj"), ("81jd6qz3k8q4a5b6c7d8e9f0gh",
      "81JD6QZ3K8Q4A5B6C7D8E9F0GH"), ("01jd6qz3k8q4a5b6c7d8e9f0gi", "01JD6QZ3K8Q4A5B6C7D8E9F0GI")] do
    for typed in [false, true] do
      let bits := (List.range 16).map fun mask =>
        if sameTarget typed (sample a 0) (sample b mask) then '1' else '0'
      IO.println s!"{typed} {a} {b} {String.ofList bits}"

end Target

namespace Target

-- Compose queue dispatch and the post-wait gate. The lookup function is the
-- writer's answer for the requested key at the instant of dispatch validation.
theorem dispatchedAndResumed (lookup typed key id before latest live ready actual)
    (dispatched : Scope.dispatch true lookup (sameId typed) (.named key id) =
        some (.tenant before.key before.id))
    (resumed : resumeWork typed id before latest live ready = some actual) :
    actual.key = key ∧ sameId typed id actual.id = true ∧
    actual.database = before.database ∧ actual.server = before.server ∧
    actual.isolation = before.isolation ∧ live = true ∧ ready = true := by
  obtain ⟨_, _, _, eq⟩ := (Scope.namedJob _ _ _ _ _ _).mp dispatched
  obtain ⟨_, hl, hr, hi, ht⟩ := admitted _ _ _ _ _ _ _ resumed
  obtain ⟨hk, hm, hd, hs, _⟩ := unchanged _ _ _ ht
  exact ⟨hk.symm.trans (Owner.tenant.inj eq).1, hi, hd.symm, hs.symm, hm.symm, hl, hr⟩

end Target
