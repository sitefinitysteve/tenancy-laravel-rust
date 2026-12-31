# A temporary queue component for Laravel Rust 0.7.0

This is a community modification. Laravel Holdings Inc. owns the upstream code under the [MIT license](laravel-rust-queue/LICENSE.md). The application selects the Git source. The tenancy crate neither includes nor patches it. Never publish the component. Its normalized manifest keeps the upstream name and exact framework dependencies, with `publish = false`.

## What to review

Start with [laravel-rust-queue 0.7.0](https://crates.io/crates/laravel-rust-queue/0.7.0), from [crates/queue at 8336a86](https://github.com/laravel/rust-framework/tree/8336a86f239bbc495434dc3fb99fad769ae12743/crates/queue). The archive contains the revision in `.cargo_vcs_info.json`. Keep the normalized manifest, README, license and src. Leave out registry metadata, the workspace manifest fragment and lockfile.

From this repository's root after a stock `cargo fetch`, extract the verified archive and generate the exact patch for the checked-out revision. A diff exit code of 1 means the trees differ.

```sh
root=$PWD
tmp=$(mktemp -d)
archive=$(find "${CARGO_HOME:-$HOME/.cargo}/registry/cache" -name laravel-rust-queue-0.7.0.crate -print -quit)
(
    set -e
    echo "2d0873c7e8057166eb76203cbbe0626ea07a87250c9cbe19adabeb26da408b2a  $archive" | shasum -a 256 -c -
    cd "$tmp"
    tar xf "$archive"
    mkdir upstream
    cp -R laravel-rust-queue-0.7.0/src laravel-rust-queue-0.7.0/Cargo.toml laravel-rust-queue-0.7.0/LICENSE.md laravel-rust-queue-0.7.0/README.md upstream/
    cp -R "$root/compat/laravel-rust-queue" community
    git diff --no-index upstream community > queue.patch || test "$?" = 1
    cd upstream
    git apply -p2 ../queue.patch
    diff -ru . ../community
) && echo "$tmp/queue.patch"
```

The patch changes only the publish flag and these parts of the queue crate.

- `queue/driver.rs` and `queue.rs` register the selected Redis store per application, validate it and retain its repository on that application's queue manager. `queue/job.rs` describes the configured behavior.
- `queue/commands/control.rs` and `queue/commands.rs` use it for commands, read-only diagnostics and signal polling. A failed read stops reservations and drains active jobs.
- `queue/worker.rs` counts errors and interrupted attempts. A configured worker refuses another attempt when it can't establish the count.
- `queue/payload.rs` takes and restores owner-checked locks and handles failed debounce reads. `queue/debounce.rs` uses the store for claims, max wait, checks and cleanup. Redis scripts compare the owner before failed-push rollback and update the latest ID and max-wait window atomically without a dispatch lock. Verify the prefix and JSON encoding against `Repository::key` and `Repository::encode` on every update.

The prototype's SHA-256 was `c3ebe475a6f61d278a90a9acd1c197a98c597ae2d0b91295e0d065b8e2f7842b`. Review the generated diff for the actual release. SQS overflow, transports, middleware, payload format and scheduler are unchanged.

## Maintenance and retirement

Laravel merged [rust-framework#1679](https://github.com/laravel/rust-framework/pull/1679) after 0.7.0. Keep the component for 0.7.0 and verify the first release with the selector against the worker tests before retiring it.

On **every** Laravel release check the [proposal](../proposals/queue-cache.md), framework upgrade guide, queue/cache source and dependency pins. Look for new cache calls, ownership or payload changes, fixes and security updates. If core covers part of this, shrink the patch against the new published source. Never widen its dependency versions to force a match. Publish a new tested tag and notify pinned users in the upgrade guide and release notes. Keep old tags immutable.

Once core covers the operations, run `scripts/test-worker` against the official version with the patch removed from the consumer template. Keep the behavioral tests in `tests/worker`, adapting the configuration and the stock expectations. Verify signal failures, in-flight work, tenant collisions, counters, lock expiry, retries, debounce, scheduler independence and strict failover. Check SQS overflow separately. Recheck the full backend matrix and an independent install and rollback. Replace the fallback in `src/framework.rs` with the supported diagnostic, or retain warnings where core doesn't expose enough information. Document the coordinated switch and supported versions before removing the copy from main.
