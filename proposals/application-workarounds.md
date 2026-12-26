# Application workarounds since 0.24.0

Pre-release review of 0.25 against Laravel Rust 0.5.0. Each row identifies what to review together and where an application still needs its own safeguards.

| Item | Change and evidence | Limits before removing a workaround |
| --- | --- | --- |
| 1 | The migration race in `tests/events.rs` runs CLI and direct work in separate SQLite processes. One worker writes the data and migration history. The other gets `MigrationBusy` and retries with no work left. Busy fresh preserves the existing data. | Every participant must use the same private local lock directory. Keep deployment exclusion across hosts and during rollout. Process exit releases the file lock. Server work may still be running after cancellation or disconnect. |
| 2 | The logout redirect returned an empty status before the reset helper. Host and path tests in `tests/isolation.rs` now see the new flash once. | Use the helper only in a verified session scope. App-specific history clearing and failed logout flows still need end-to-end checks. |
| 3 | A real worker warned for prepared broadcast delivery alongside a custom job. The default now warns only for the custom job in that test. | Check custom delivery retries and explicit override settings before removing configuration. |
| 4 | `tests/load.rs` checks registered and leased pools after a burst. The guide distinguishes reservations, pools and server connections. | Size the server for the whole deployment. Counts are local snapshots. |
| 5 | The hold tests in `tests/deprovisioning.rs` and `tests/events.rs` cover warm work, restart in a second process, prune, export, resume, stale handles and finalization. | Upgrade every participant first. Drain remote workers yourself. Simultaneous transitions, interrupted exports and scheduled closure interactions need further server testing. |
| 6–8 | `tests/isolation.rs` checks bound IDs and deferred construction. `tests/queue.rs` exercises required jobs and subsequent tenant work. | Opt in per job. Keep failure hooks scoped. The optional source check cannot prove correct construction or propagation. More cancellation and transaction callback coverage is needed. |
| 9 | A custom visit in `tests/http.rs` checks refusal before reset, clean entry and local logout. | Keep eligibility, step-up and revocation decisions in the application. Check multi-device behavior in the deployed session store. |
| 10–11 | `tests/http.rs` exercises selected roots. `tests/signed.rs` uses a queue worker with explicit route hosts. | Keep existing links. Ordinary host overrides need a public Laravel signer accepting the final origin. |
| 12 | The warmed SQLite regression in `tests/provisioning.rs` counted 40 relevant statements for 20 bindings before and 20 after. All admission checks remained enabled. | These are binding counts, not page totals. Individual runs varied from 8.39 to 28.08 ms before and one joined run took 11.07 ms. No paired speedup established. A cached model could hide intervening writes, so current model reads and initial identification stay separate. |
| 13–14 | `tests/commands.rs` checks sweep outcomes and central restoration. `tests/provisioning.rs` checks recorded step progress across failure and retry. | Keep application display, retry and polling policy. Parallel progress readers and pruning during a read need further checks. |
| 15 | The migration race passes the test owner's namespace to a separate worker. | Keep the owner alive. Isolate queues and caches separately. Server cleanup after cancellation remains unverified. |
| 16 | Deferred PostgreSQL schema reuse. | Keep cold setup. Before claiming a warm schema, prove clean data, role ownership, grants, identities, sequences, fingerprints and recovery from interrupted or concurrent claims on disposable PostgreSQL. |
| 17 | Standalone seeding stays serial. Eight tenants ran the one-insert seeder over four alternating pairs. Serial rounds took 4.02–12.81 ms and four-way rounds took 2.74–14.27 ms. Both produced identical rows and left central empty. | A synthetic warm SQLite experiment cannot establish a bottleneck on the target server. Keep failure, skip, output ordering and cancellation checks as requirements for any command change. |
| 18 | Two HTTP returns compete for one encrypted result in `tests/http.rs`. Only one wins. A different tenant, browser or purpose cannot claim it in the test. | Install the optional central table first. Keep provider state validation, account choice and login local. The test also checks expiry. Session replacement, key reuse and storage failures need additional integration coverage. |

## Verification

The package build used the existing dependency resolution, disabled debug information and incremental compilation, and stayed in the repository's own target directory.

```sh
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 CARGO_TARGET_DIR="$PWD/target"
cargo test --offline --test provisioning ordinary_admission -- --nocapture
cargo test --offline --test commands compare_serial_and_bounded_seed_work -- --ignored --nocapture
cargo test --offline -j 3 --test provisioning --test http --no-fail-fast
TENANCY_TEST_CACHE=tenant-database cargo test --offline --test cache
cargo clippy --offline --all-targets -j 3
cargo test --offline --no-fail-fast -j 3
cargo test --offline --test events coordinated_work_accepts
(cd docs && npm run build -- --outDir ../target/docs-025)
cargo fmt --check
python3 scripts/check-tenant-scope --self-test
git diff --check
```

The initial SQLite suite before the pending handout regression test reported 750 passed, 0 failed and 114 ignored, including 109 ignored documentation examples. This excludes two nested worker summaries. The separate seed experiment passed once. The SQLite tenant-database cache run reported 53 passed and 1 ignored. Formatting, Clippy, the optional scanner self-test and the diff check passed.

The first suite after joining admission failed the move-back test because its trigger excluded queries mentioning the provisioning table. The trigger now includes joined tenant reads. The test still requires both the competing move and a refused binding. The rerun passed 125 provisioning tests and 39 HTTP tests before the final full run.

The pending handout test in `tests/events.rs` first failed on a direct pending build. It now checks that a busy target stays pending and that the previous pending model cannot migrate or drop storage once a customer claims it. The local VitePress build also passed.

The release candidate passed 752 tests with 114 ignored on SQLite. A parallel run had reported a busy hold. A regression now verifies that a duplicate file descriptor cannot keep the operation locked after it ends. The same 15 focused tests passed on disposable PostgreSQL 19 databases and schemas and MySQL 8.4. They cover admission, holds, pending handouts, busy migrations, sessions, handoffs, impersonation, worker links, jobs, subdomains, pool counts and sweeps.

Server-only tests may return early and appear successful in the harness. PostgreSQL database, schema, mixed and row isolation, MySQL and Redis are covered separately by the release CI matrix. The tests above do not establish full isolation under every backend, cancellation, key reuse or distributed rollout scenario.
