import Rollout
import Slugs
import StoreNames
import Lean
import Namespaces
import Target
import Rows
import Lookup

open Lean in
run_cmd do
  let env ← getEnv
  let modules := [`StoreNames, `CacheNames, `Scope, `Target, `Namespaces, `Lookup, `Rows, `Slugs, `Rollout]
  let allowed := [`propext, `Quot.sound, `Classical.choice]
  for mod in modules do
    let some idx := env.getModuleIdx? mod | throwError "Missing module {mod}"
    let mut checked := 0
    for decl in env.header.moduleData[idx.toNat]!.constants do
      if let .thmInfo thm := decl then
        for ax in ← collectAxioms thm.name do
          unless allowed.contains ax do
            throwError "{thm.name} depends on unapproved axiom {ax}"
        checked := checked + 1
    if checked == 0 then throwError "No theorems checked in {mod}"
