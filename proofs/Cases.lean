import Rollout
import Slugs
import StoreNames
import Lookup
import Rows
import Namespaces
import Target

def main (args : List String) : IO Unit := do
  match args with
  | ["cache-names.tsv"] => CacheNames.examples
  | ["tenant-names.tsv"] => Namespaces.examples
  | ["scope.txt"] => Scope.examples
  | ["rollouts.txt"] => Rollout.examples
  | ["slugs.txt"] => Slugs.examples
  | ["rows.txt"] => Rows.examples
  | ["stores.tsv"] => StoreNames.examples
  | ["lookup.txt"] => Lookup.examples
  | ["targets.txt"] => Target.examples
  | _ => throw (IO.userError "unknown proof fixture")
