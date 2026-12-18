# The tests behind each guarantee

[How tenants are kept apart](/guide/isolation) lists what the package promises. This page lists the tests that prove each promise, so you can read them, run them, and see them pass.

Every test here runs in CI on every push and once a day: on SQLite, PostgreSQL (a database per tenant, a schema per tenant, and shared tables with row-level security), and MySQL, against both the oldest and the newest Laravel Rust release the package supports. A test that names a backend in its section runs only there.

## How a test catches a leak

A test that only checks the happy path can pass while tenants leak. These tests are built so a leak fails them.

- **The central database is a trap.** The test application's central database has a `projects` table, with the same name as every tenant's. A query that strays from a tenant to central finds central's rows, and the test's assertion on the tenant's rows fails. A test that only checked for errors would miss it.
- **Tenants are given data that tells them apart.** Each tenant writes rows named after itself, and each assertion checks the exact rows it gets back, so one tenant reading another's rows can't go unnoticed.
- **A fix comes with a test that failed first.** When a leak is found, the test that shows it is written before the fix and seen to fail, then seen to pass with the fix. The test stays, so the leak can't come back.
- **Load is real.** The [load tests](#under-load) run many tenants at once, on fewer connections than they need, on several operating system threads, and in bursts of requests, jobs, and checks.

A test in the package's own suite checks that every test named on this page still exists, so the page can't point at a test that has been renamed or removed.

## Run them yourself

```shell
git clone https://github.com/sitefinitysteve/tenancy-laravel-rust
cd tenancy-laravel-rust
cargo test                                   # SQLite, no server needed

# PostgreSQL or MySQL: a server URL with no database name
TENANCY_TEST_SERVER=postgres://postgres@127.0.0.1:5432 cargo test
TENANCY_TEST_SERVER=postgres://postgres@127.0.0.1:5432 TENANCY_TEST_ISOLATION=schema cargo test
TENANCY_TEST_SERVER=mysql://root@127.0.0.1:3306 cargo test

# Shared tables: use an ordinary role, not a superuser, which row-level security doesn't apply to
TENANCY_TEST_ROWS_SERVER=postgres://app:password@127.0.0.1:5432 cargo test --test rows
```

## Work stays with its tenant

A request, job, or `run` block is bound to one tenant for its whole life, through every kind of async control flow.

- [`a_spawned_task_keeps_its_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_task_without_a_context_reaches_nothing`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`tenants_interleaved_on_one_task_stay_apart`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`nested_scopes_each_run_as_their_own_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`another_connection_inside_a_tenant_is_still_the_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_tenants_connection_kept_from_its_work_reaches_nothing_from_other_work`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_tenants_sqlite_connection_cant_reach_another_database_file`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (SQLite)
- [`no_connection_of_the_applications_can_pass_for_a_tenants_pool`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_transaction_stays_in_its_own_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_panic_or_a_cancelled_future_leaves_no_tenant_behind`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_body_read_after_the_request_reads_the_tenants_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_finish_callback_from_a_tenants_request_runs_as_that_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_finish_callback_runs_where_it_was_registered`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_finish_callback_from_a_tenants_job_runs_as_that_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_tenant_signed_up_during_a_central_request_gets_a_database_of_its_own`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_streamed_response_reads_the_tenants_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`an_applications_global_middleware_runs_as_the_requests_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`the_current_tenant_follows_the_scope`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/scope.rs)
- [`tenants_running_at_once_never_see_each_other`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/scope.rs)

## Work that outlives its tenant

A tenant can be deleted while some of its work is still running, such as a slow job or a streamed export, and its key given to a new tenant. That work fails from then on. It never reads the new tenant's data, and `Tenant::current()` never hands it the new tenant.

- [`work_still_running_when_its_tenant_is_deleted_never_reaches_the_next_owner_of_the_key`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`tenants_deleted_and_recreated_under_load_never_reach_each_other`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs)
- [`a_tenant_isnt_dropped_while_its_work_still_holds_its_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_deleted_tenants_late_write_never_reaches_the_next_owner_of_its_key`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/rows.rs) (shared tables)
- [`a_lookup_that_finishes_after_its_tenant_is_deleted_isnt_remembered`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`a_session_doesnt_outlive_its_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`an_impersonation_token_doesnt_outlive_its_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_job_doesnt_run_as_a_later_tenant_with_the_same_key`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs)
- [`a_queued_copy_never_reaches_a_later_tenant_given_the_same_key`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs)
- [`a_tenant_given_a_deleted_tenants_key_never_receives_its_copies`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs)
- [`a_tenant_given_a_deleted_tenants_primary_key_in_the_same_transaction_keeps_only_its_own_attachments`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs)
- [`a_tenant_inserted_by_hand_with_a_deleted_tenants_primary_key_gets_none_of_its_copies`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs): a value kept for the deleted tenant can't rename it, and it gets none after a rename of its own, nor can it take the deleted tenant's key
- [`a_rename_whose_model_hook_picks_a_deleted_tenants_key_gets_none_of_its_copies`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs)
- [`a_tenant_kept_past_its_deletion_never_reaches_the_attachments_of_its_successor`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs): `detach` and `is_attached_to`
- [`a_record_detached_as_its_tenant_is_renamed_in_one_transaction_leaves_no_copy`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs)
- [`a_tenant_keeps_its_copies_when_its_key_changes`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs): an update that changes its key is refused and rolled back, and `rename` carries them

It works because every connection pool a tenant opens gets a name no pool had before. Work holds the name of the pool it started on, so once that pool is closed, the work's next query has nowhere to go and fails. And `drop_database()` waits for work that's mid-query or mid-transaction to finish before it deletes anything, so nothing the old tenant writes lands after the delete:

<figure class="sync-diagram-figure">
  <svg
    class="sync-diagram"
    viewBox="0 0 640 250"
    role="img"
    aria-label="Work bound to the first acme holds the connection tenant_acme#1. When that tenant is deleted, the pool is closed and its name is never used again, so the work's next query fails. The new acme gets a new pool, tenant_acme#2, which only its own work uses."
  >
    <title>Why work that outlives its tenant fails instead of leaking</title>
    <defs>
      <marker id="proof-arrow-brand" markerWidth="8" markerHeight="8" refX="7" refY="4" orient="auto">
        <polygon points="0,1 8,4 0,7" fill="var(--vp-c-brand-1)" />
      </marker>
      <marker id="proof-arrow-warn" markerWidth="8" markerHeight="8" refX="7" refY="4" orient="auto">
        <polygon points="0,1 8,4 0,7" fill="var(--vp-c-warning-1)" />
      </marker>
    </defs>

    <rect x="16" y="12" width="608" height="104" rx="10" class="sync-group" />
    <text x="30" y="32" class="sync-group-label">THE FIRST ACME · ID 1 · DELETED</text>
    <rect x="30" y="44" width="176" height="58" rx="8" class="sync-card" />
    <text x="118" y="68" text-anchor="middle" class="sync-title">A slow job</text>
    <text x="118" y="88" text-anchor="middle" class="sync-mono">tenant_acme#1</text>
    <line x1="206" y1="73" x2="234" y2="73" class="sync-edge-warn" marker-end="url(#proof-arrow-warn)" />
    <rect x="238" y="44" width="176" height="58" rx="8" class="sync-card" />
    <text x="326" y="68" text-anchor="middle" class="sync-title">Pool #1 closed</text>
    <text x="326" y="88" text-anchor="middle" class="sync-muted">The name is never reused</text>
    <line x1="414" y1="73" x2="442" y2="73" class="sync-edge-warn" marker-end="url(#proof-arrow-warn)" />
    <rect x="446" y="44" width="164" height="58" rx="8" class="sync-card sync-card-warn" />
    <text x="528" y="68" text-anchor="middle" class="sync-title">Next query fails</text>
    <text x="528" y="88" text-anchor="middle" class="sync-muted">No connection #1</text>

    <rect x="16" y="134" width="608" height="104" rx="10" class="sync-group" />
    <text x="30" y="154" class="sync-group-label">THE NEW ACME · ID 2 · SAME KEY</text>
    <rect x="30" y="166" width="176" height="58" rx="8" class="sync-card sync-card-brand" />
    <text x="118" y="190" text-anchor="middle" class="sync-title">Its requests</text>
    <text x="118" y="210" text-anchor="middle" class="sync-mono">tenant_acme#2</text>
    <line x1="206" y1="195" x2="234" y2="195" class="sync-edge-brand" marker-end="url(#proof-arrow-brand)" />
    <rect x="238" y="166" width="372" height="58" rx="8" class="sync-card" />
    <text x="424" y="190" text-anchor="middle" class="sync-title">Its own database, on a pool only it uses</text>
    <text x="424" y="210" text-anchor="middle" class="sync-muted">The first acme's work can't reach it</text>
  </svg>
</figure>

## Nothing reaches central data by accident

- [`central_leaves_the_tenant_behind_from_anywhere`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_route_in_no_group_still_runs_as_the_hosts_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`no_tenant_can_take_over_a_central_domain`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`tenant_and_central_routes_stay_apart`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`nothing_reaches_central_data_without_saying_so`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/central.rs) (strict mode)
- [`a_job_that_says_nothing_reaches_nothing`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/central.rs) (strict mode)
- [`a_worker_fails_a_tenants_job_that_forgets_tenant_aware`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/central.rs) (strict mode): the job fails without writing anywhere, and a job tenant work dispatches inside `tenancy::central(..)` runs centrally
- [`strict_mode_isnt_warned_about`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`a_name_isnt_shared_by_work_that_says_nowhere`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/central.rs) (strict mode)
- [`a_transaction_built_outside_a_tenants_work_reaches_no_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/central.rs) (strict mode)

## No tenant gets central, system, or another tenant's database

- [`no_tenant_can_be_given_the_central_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`no_tenant_can_use_a_copy_of_the_central_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_database_that_becomes_a_copy_of_the_central_one_is_refused_when_its_next_checked`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_tenant_whose_database_cant_be_checked_doesnt_run`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`no_two_tenants_can_share_a_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`the_central_password_provider_is_never_asked_for_a_tenants_own_server`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/scope.rs) (PostgreSQL and MySQL)
- [`with_a_schema_a_tenant_isnt_dropped_while_work_bound_to_it_could_still_write`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (PostgreSQL schemas)
- [`with_a_schema_a_tenant_cant_be_dropped_from_its_own_work`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (PostgreSQL schemas)
- [`no_two_tenants_can_run_under_one_key`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_replica_thats_behind_cant_hide_the_tenant_a_database_belongs_to`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`no_tenant_can_be_given_a_connection_the_application_configures`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_tenants_database_user_reaches_no_other_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (MySQL, with `TENANCY_DATABASE_USERS`)
- [`a_tenant_cant_take_over_an_account_it_didnt_make`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (MySQL, with `TENANCY_DATABASE_USERS`)
- [`a_database_a_deleted_tenant_left_behind_never_reaches_the_next_owner_of_its_key`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_database_that_doesnt_say_whose_it_is_runs_only_once_adopted`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_tenants_postgresql_role_can_manage_nothing_beyond_its_own_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (PostgreSQL, with `TENANCY_DATABASE_USERS`)
- [`turning_postgresql_roles_on_hands_an_existing_database_to_its_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (PostgreSQL, with `TENANCY_DATABASE_USERS`)
- [`a_record_that_names_its_tenant_twice_still_runs_but_one_naming_two_tenants_never_does`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`creating_a_tenants_database_twice_at_once_leaves_it_working`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`tenants_adopt_never_takes_another_tenants_database_or_a_copy_of_the_central_one`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_new_tenants_database_is_built_from_the_dump`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/commands.rs) (SQLite)
- [`a_new_database_copied_from_a_template_that_holds_tables_is_its_tenants`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/template.rs) (PostgreSQL)
- [`a_tenants_postgresql_role_reads_and_makes_nothing_in_the_central_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (PostgreSQL, with `TENANCY_DATABASE_USERS`)
- [`no_tenant_gets_a_postgresql_role_while_every_role_may_create_in_the_central_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (PostgreSQL, with `TENANCY_DATABASE_USERS`)
- [`an_ordinary_application_role_gives_tenants_roles_but_never_a_database_it_cant_close`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (PostgreSQL, with `TENANCY_DATABASE_USERS`), signed in as a role that isn't a superuser
- [`a_record_a_tenants_postgresql_role_forges_is_never_read`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (PostgreSQL, with `TENANCY_DATABASE_USERS`)
- [`a_postgresql_role_a_deleted_tenant_left_behind_never_goes_to_the_next_owner_of_its_key`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (PostgreSQL, with `TENANCY_DATABASE_USERS`)
- [`a_tenants_postgresql_role_granted_rights_elsewhere_still_goes_with_its_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (PostgreSQL, with `TENANCY_DATABASE_USERS`)
- [`a_tenants_schema_is_dumped_with_postgresql_roles_on`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (PostgreSQL, with `TENANCY_DATABASE_USERS`), where a `pg_dump` as new as the server is installed

## Schemas and roles

These run with `TENANCY_TEST_ISOLATION=schema` on PostgreSQL.

- [`a_tenants_schema_is_all_its_connection_sees`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`the_public_schema_cant_be_on_a_tenants_search_path`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_schema_on_the_search_path_cant_be_a_tenants`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_tenants_own_role_cant_reach_another_schema`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_tenant_cant_become_a_role_it_didnt_make`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_twin_that_names_a_role_it_didnt_make_stops_the_first_tenant_too`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_role_left_behind_by_another_tenant_is_never_taken_over`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`an_unmarked_role_is_only_taken_as_the_tenants_when_it_owns_just_the_tenants_schema`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_tenants_role_is_dropped_only_while_no_other_process_is_working_on_it`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`with_login_roles_a_tenant_cant_reset_its_way_out_of_its_schema`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (with `TENANCY_SCHEMA_USERS`)
- [`with_login_roles_a_tenant_never_takes_over_a_role_it_didnt_make`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (with `TENANCY_SCHEMA_USERS`)
- [`with_login_roles_dropping_a_tenant_ends_its_connections_in_other_processes`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (with `TENANCY_SCHEMA_USERS`)
- [`with_login_roles_the_server_never_sees_a_password_and_migrate_sets_it_again`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) (with `TENANCY_SCHEMA_USERS`)
- [`a_tenants_shared_login_can_reset_its_role_without_login_roles`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs) shows the limit of `TENANCY_SCHEMA_ROLES` on its own

## Shared tables with row-level security

These run on PostgreSQL with `TENANCY_TEST_ROWS_SERVER`, as an ordinary role.

- [`tenants_share_tables_and_see_only_their_own_rows`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/rows.rs)
- [`a_tenant_cant_touch_or_forge_another_tenants_rows`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/rows.rs)
- [`tenants_interleaved_on_one_task_see_their_own_rows`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/rows.rs)
- [`dropping_a_tenant_deletes_its_rows_and_no_others`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/rows.rs)
- [`a_role_that_bypasses_row_level_security_is_refused`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/rows.rs)
- [`a_value_is_unique_within_a_tenant_and_not_across_them`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/rows.rs)
- [`a_row_cant_refer_to_another_tenants_row`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/rows.rs)
- [`a_unique_index_or_foreign_key_that_spans_tenants_is_refused`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/rows.rs)
- [`a_tenant_isnt_dropped_while_work_bound_to_it_could_still_write`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/rows.rs)
- [`a_tenant_cant_be_dropped_from_its_own_work`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/rows.rs)

## Requests find the right tenant, and only it

- [`a_request_runs_as_the_tenant_its_subdomain_names`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`a_subdomain_that_isnt_a_tenant_reaches_nothing`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`a_tenants_domain_cant_be_asked_for_another_tenants_path`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_key_that_differs_only_in_case_isnt_another_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_header_cant_name_a_tenant_by_another_spelling`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_host_with_a_trailing_dot_is_the_same_host`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_reserved_key_names_no_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_header_is_ignored_unless_one_is_configured`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`a_header_and_an_origin_must_name_the_same_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`a_tenant_thats_down_or_pending_takes_no_requests`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)

## Sessions, sign-ins, and impersonation

- [`a_cookie_session_stays_in_its_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_memory_session_stays_in_its_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_central_session_isnt_taken_at_a_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_session_can_be_kept_in_the_tenant_its_path_names`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_request_that_writes_is_refused_with_another_tenants_session`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`an_impersonation_token_signs_in_once_at_its_own_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`an_impersonation_token_says_who_is_impersonating`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`a_sign_in_link_from_central_signs_in_at_the_tenants_domain`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs): its impersonator isn't taken for a later sign-in's
- [`only_a_tenants_own_users_can_be_impersonated`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`the_table_of_impersonation_tokens_signs_nobody_in`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`an_impersonation_token_only_sends_its_bearer_to_a_path_on_the_tenants_domain`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`a_test_can_seed_a_tenants_session`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs): a session that names a key without a primary key is replaced

## Cache, files, channels, search, and throttles

- [`the_database_cache_keeps_each_tenants_values_apart`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`a_cache_key_names_the_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`a_shared_cache_store_keeps_tenants_apart_only_under_the_tenants_cache_key`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_tenant_flushing_a_shared_cache_store_clears_every_tenants_entries`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_tenant_flushing_the_database_cache_clears_only_its_own_entries`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_cache_store_every_tenant_shares_is_warned_about`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`a_database_cache_store_is_warned_about_only_where_tenants_share_it`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`a_database_cache_store_pinned_to_one_connection_is_warned_about`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`a_cache_that_fails_over_to_a_shared_store_is_warned_about`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`a_failover_caches_locks_are_warned_about_only_in_its_first_store`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`unpinning_a_cache_store_says_where_unique_jobs_keep_their_locks`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`a_cache_table_named_with_its_schema_is_warned_about`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`a_cache_store_you_define_is_told_how_to_change_it_in_code`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`the_database_cache_store_is_warned_about_with_shared_tables`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/rows.rs)
- [`a_tenants_asset_is_served_only_to_that_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_tenants_channel_can_be_joined_only_from_that_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`a_search_finds_only_the_tenants_rows`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_throttle_counts_each_tenants_requests_apart`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`a_rate_limit_keyed_with_the_tenants_cache_key_counts_each_tenant_apart`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/http.rs)
- [`a_tenant_given_a_deleted_tenants_key_inherits_nothing_left_under_its_names`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_tenants_schema_is_dumped_without_its_data`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`an_internal_error_doesnt_tell_a_client_how_tenants_are_kept`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)

## Signed URLs, settings, and closing tenants

- [`a_signed_link_works_only_for_the_tenant_it_was_signed_for`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/signed.rs)
- [`a_signed_links_tenant_cant_be_changed_or_doubled`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/signed.rs)
- [`a_signed_api_link_cant_be_taken_to_another_tenant_by_its_header`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/signed.rs)
- [`a_tenants_link_is_signed_only_as_that_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/signed.rs)
- [`the_signature_must_cover_a_links_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/signed.rs)
- [`a_tenants_signed_link_never_runs_centrally`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/signed.rs): a link on a central domain to a route that can't identify its tenant isn't signed, and one made by hand, or to a central route whose parameter is called `{tenant}`, is refused before its handler is entered, with or without strict mode
- [`a_route_cant_take_a_signed_links_tenant_for_its_own`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/signed.rs)
- [`a_signed_link_is_refused_wherever_an_unchecked_route_could_answer_it`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/signed.rs): a catch-all on another central domain or a fallback doesn't stop a link to the tenant's route, and a route in neither group that could answer the link, a parameter after text, or a fallback, refuses it before its handler is entered
- [`an_api_link_identified_by_path_still_needs_the_api_to_identify_its_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/signed.rs)
- [`an_api_link_is_signed_only_when_the_api_can_identify_its_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/signed.rs): with neither `TENANCY_HEADER` nor `TENANCY_ORIGIN`, an `api` link isn't signed
- [`a_tenant_on_its_own_domain_signs_links_there`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/signed.rs)
- [`a_signed_link_on_a_central_domain_keeps_the_central_session`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/signed.rs): with database sessions, the handler reads the central host's session
- [`each_tenant_has_settings_of_its_own`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/settings.rs)
- [`work_running_as_a_tenant_reads_its_own_settings`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/settings.rs)
- [`a_later_tenant_given_a_deleted_tenants_key_never_sees_its_settings`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/settings.rs)
- [`a_deleted_tenants_settings_go_with_it`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/settings.rs): a handle kept from before can't write them back
- [`a_tenant_given_a_deleted_tenants_primary_key_in_the_same_transaction_keeps_only_its_own_settings`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/settings.rs)
- [`a_closed_tenant_is_deleted_with_its_database_once_its_time_comes`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/closing.rs): a new tenant given its key starts empty
- [`a_reopened_tenant_is_kept`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/closing.rs)
- [`tenants_are_closed_and_reopened_from_the_console`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/closing.rs): leaving out `--tenant` never closes every tenant
- [`closing_tenants_isnt_offered_for_shared_tables_yet`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/rows.rs)

## Events, commands, and checks

- [`a_new_tenants_database_is_announced_once_when_its_ready`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/events.rs)
- [`a_dropped_database_is_announced_with_the_tenant_that_owned_it`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/events.rs)
- [`a_pending_tenant_cleared_away_is_announced_after_its_row_is_gone`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/events.rs)
- [`a_pending_tenant_given_out_before_its_build_failed_is_kept`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/events.rs)
- [`tenants_run_runs_a_command_as_each_tenant_in_turn`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/commands.rs)
- [`a_rollout_stops_when_a_tenant_tried_first_fails`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/commands.rs)
- [`a_rollout_stops_after_the_first_group_with_a_failure`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/commands.rs)
- [`a_rollout_refuses_a_first_tenant_it_wouldnt_migrate`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/commands.rs)
- [`a_rollout_plan_lists_its_stages_and_changes_nothing`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/commands.rs): no migration, and no database for a tenant without one
- [`requiring_migrations_names_the_tenants_a_stopped_rollout_left_behind`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/commands.rs)
- [`deploy_commands_see_a_tenant_a_replica_thats_behind_doesnt_have`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/commands.rs): listed, migrated, checked, put down and up, closed and reopened, and cleared away when pending
- [`a_command_of_your_own_finds_a_tenant_a_replica_thats_behind_doesnt_have`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/commands.rs)
- [`a_database_built_while_a_replica_is_behind_is_still_announced`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/events.rs): its listener keeps the tenant's settings, runs the tenant's jobs, and finds the tenant as the current one
- [`putting_a_tenant_down_and_up_is_announced`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/events.rs): each event carries the state the command left the tenant in
- [`a_tenant_named_twice_in_two_spellings_is_migrated_once`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/commands.rs)
- [`a_packages_tenant_migrations_build_each_tenant_and_never_the_central_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/commands.rs)
- [`a_tenant_migration_added_twice_keeps_the_application_from_starting`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/commands.rs)
- [`tenants_run_takes_an_isolated_commands_lock_for_each_tenant_apart`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/commands.rs)
- [`two_tenants_given_one_database_fail_the_check`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`a_database_no_tenant_has_and_missing_migrations_are_warned_about`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`the_check_reads_its_records_from_the_writer_when_a_replica_is_behind`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs): no warning about a rename or a deletion the replica hasn't seen
- [`requiring_migrations_fails_the_check_for_a_tenant_with_one_pending`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`a_migration_history_that_cant_be_read_is_told_apart_from_a_pending_one`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`requiring_migrations_is_refused_with_shared_tables`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/rows.rs)
- [`the_check_changes_nothing`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs): not even an empty SQLite file
- [`settings_no_tenant_owns_are_warned_about`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`attachments_made_under_another_key_are_warned_about`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`a_sqlite_tenants_table_that_reuses_primary_keys_is_warned_about`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs): however its `INTEGER` primary key is written, whatever names its other columns have, and whatever the case of its name

## Jobs, workflows, and synced records

- [`a_job_runs_as_the_tenant_that_dispatched_it`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs)
- [`a_worker_runs_a_job_as_its_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs)
- [`a_worker_warns_about_a_tenants_job_that_ran_centrally`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs)
- [`a_job_listed_as_central_isnt_warned_about`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs)
- [`jobs_for_two_tenants_on_one_worker_each_link_to_their_own_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs)
- [`a_tenants_job_waits_in_the_central_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_failed_hook_can_run_as_the_jobs_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_queue_that_would_follow_a_tenants_connection_stops_the_application`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_job_that_names_a_tenant_without_its_primary_key_doesnt_run`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs)
- [`a_unique_job_keyed_with_the_tenants_cache_key_runs_for_each_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs)
- [`a_unique_job_not_keyed_with_the_tenant_is_dropped_for_another_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs)
- [`a_tenants_unique_job_lets_go_of_its_lock_when_locks_are_kept_centrally`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs)
- [`a_ulid_recorded_in_uppercase_still_names_its_tenant_and_no_other_key_bends`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/src/scope.rs)
- [`an_attach_waiting_for_room_holds_up_no_central_writes`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs)
- [`work_that_names_a_tenant_without_its_primary_key_isnt_taken_for_central`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`a_workflow_waits_in_the_central_database_and_its_steps_run_as_its_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs)
- [`a_workflow_cannot_start_under_another_owner`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs): a start built as one tenant and awaited as another, or centrally, saves nothing
- [`a_job_with_only_a_tenant_id_never_runs_centrally`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs)
- [`a_job_whose_tenant_id_isnt_text_never_runs`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs)
- [`a_workflow_lookup_cannot_be_awaited_by_another_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs): a `find` or `waiting_for` built as one tenant and awaited as another, or centrally, returns an error
- [`a_workflow_lookup_moved_to_another_tenant_while_it_reads_returns_an_error`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs)
- [`a_workflow_start_moved_to_another_tenant_while_it_saves_returns_an_error`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs): a start moved partway through returns an error, not the first tenant's run ID
- [`a_central_workflow_start_or_lookup_cant_be_awaited_nowhere`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs) (strict mode)
- [`a_workflow_run_with_no_owner_belongs_to_no_one`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs): a run tagged as 0.18 tagged them, or started with Laravel's own start, is found by neither a tenant nor central
- [`a_workflow_that_relabels_itself_still_belongs_to_its_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs): changing the `tenant` label in a run doesn't change who finds it
- [`a_workflow_that_overwrites_its_owner_belongs_to_no_one`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs): a run that writes another tenant's owner, or central's, into `tenancy.owner` is found by no one
- [`a_workflows_output_and_error_are_only_its_tenants`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs)
- [`central_workflow_keys_and_tokens_never_meet_a_tenants`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs): a central `unique` key or token written as the text of a tenant's neither returns nor resumes the tenant's run, and the other way round
- [`central_and_tenant_claims_on_the_same_text_each_keep_their_own_values`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs): a tenant's early resume of a claimed token reaches its own run, not a central run that claimed the same text
- [`a_unique_key_held_by_a_run_from_before_0_19_returns_no_run`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs): a `unique` start that finds another owner's unfinished run returns an error, not its ID
- [`a_primary_key_that_differs_only_in_case_never_shares_a_name`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/text_keys.rs): cache, Redis, storage, channel and workflow names for `AbC` and `abc` differ in any case
- [`a_later_tenant_whose_key_differs_only_in_case_never_reaches_a_waiting_run`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/text_keys.rs): on MySQL, a later tenant `abc` neither shares a deleted `AbC`'s `unique` key nor resumes its run
- [`a_tenant_whose_key_differs_only_in_case_never_gets_a_deleted_tenants_synced_records`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/text_keys.rs): on MySQL, a later tenant `abc` never receives the synced records a deleted `AbC` left behind, and forgetting `AbC` never takes `abc`'s
- [`attachments_made_before_their_table_compared_case_stay_each_tenants_own`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/text_keys.rs): the same with a table made before 0.19, which `tenants:check` fails
- [`an_attachment_a_case_blind_table_would_give_another_tenant_is_refused`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/text_keys.rs): on MySQL, with tenants `AbC` and `abc` both alive and a table made before 0.19
- [`a_synced_record_found_for_another_whose_key_differs_only_in_case_is_never_copied`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/text_keys.rs): on MySQL, `X1`'s columns are never copied in for `x1`
- [`renaming_a_tenant_never_moves_the_attachments_of_one_whose_key_differs_only_in_case`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/text_keys.rs): on MySQL, with a table made before 0.19
- [`deleting_a_synced_record_never_ends_the_attachments_of_one_whose_key_differs_only_in_case`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/text_keys.rs): on MySQL, with a table made before 0.19
- [`a_tenants_unique_workflow_key_never_holds_another_tenants_run`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/queue.rs): two tenants' `unique` starts with the same key each start a run
- [`a_tenant_finds_only_its_own_workflow_runs`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`attaching_a_record_copies_it_into_that_tenant_alone`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs)
- [`a_records_changes_reach_every_attached_tenant_and_no_other`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs)
- [`a_rolled_back_write_never_reaches_a_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs)
- [`syncing_from_inside_another_tenant_reaches_only_the_tenant_it_names`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs)
- [`attaching_inside_a_tenant_a_replica_has_at_its_old_database_keeps_the_tenants_connection`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs)

## Provisioning

- [`a_new_tenant_is_closed_until_its_setup_is_done_and_each_step_runs_once`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_signup_that_rolls_back_leaves_no_provisioning_and_no_run`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_failed_step_keeps_the_tenant_closed_and_a_retry_runs_only_what_hadnt_finished`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_lost_start_is_started_once_by_the_dispatch_command`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_lost_start_is_started_again_however_often_its_synced_records_change`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_tenant_replaced_under_its_key_stops_the_old_provisioning_before_its_next_step`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_deleted_tenants_provisioning_goes_with_it_and_a_successor_starts_afresh`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_tenant_given_a_deleted_tenants_primary_key_in_the_same_transaction_is_set_up_afresh`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): committed or rolled back, under a new key and the same one
- [`an_on_ready_left_by_a_tenant_removed_without_its_events_never_runs_as_its_successor`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_tenant_given_a_deleted_tenants_primary_key_and_key_is_never_set_up_on_its_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): the database left behind, with its data, stops the successor's provisioning
- [`a_record_attached_before_setup_never_reaches_a_database_a_deleted_tenant_left_behind`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_record_attached_to_a_tenant_given_a_removed_tenants_primary_key_mid_setup_isnt_copied_into_its_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): the removed tenant's setup is under way at the database it's given
- [`a_tenant_created_where_another_left_its_rows_starts_with_none_of_them`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): its provisioning, attachment and settings
- [`a_tenant_given_a_deleted_tenants_primary_key_and_database_by_hand_is_never_opened_on_it`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): under another key, at the same database; a value kept for the deleted tenant can't rename it, an update through one to a new key takes nothing, and nor does a rename of its own, which can't take the deleted tenant's key
- [`a_tenant_renamed_by_a_query_is_closed_until_it_is_given_its_key_back_and_renamed`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): saving the model with another change doesn't follow it, and a value from before the rename can't rename it
- [`a_tenant_renamed_whose_database_is_named_from_its_key_is_closed_until_its_database_moves`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_handle_kept_past_its_tenant_never_reaches_the_provisioning_of_one_given_its_primary_key`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): and finds none once its tenant is deleted
- [`an_on_ready_cleaning_up_after_a_deleted_tenant_leaves_its_successors_provisioning_alone`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): another process provisions a successor as the cleanup runs
- [`a_provisioning_recorded_for_another_version_of_the_recipe_stops`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_run_resumed_by_a_new_version_of_its_recipe_stops_before_its_steps_replay`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): a step the old version finished saved a value the new one can't read
- [`a_tenant_made_before_provisioning_is_closed_until_it_is_adopted`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`an_on_ready_that_fails_leaves_the_tenant_ready_and_is_dispatched_again`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`changes_to_a_tenants_synced_records_dont_put_off_its_on_ready`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`an_on_ready_dispatched_again_moves_its_provisionings_updated_at_on`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`provisioning_is_central_work_and_a_tenant_has_one`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_tenant_that_isnt_ready_has_its_database_built_by_nothing_else`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): refused before anything is made for it
- [`a_record_attached_before_setup_is_copied_in_before_the_recipes_steps_run`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_record_detached_while_a_tenant_is_set_up_is_gone_before_it_opens`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_record_detached_while_a_tenant_waits_to_be_adopted_is_gone_once_it_opens`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_detach_whose_copy_was_never_removed_is_put_right_before_the_tenant_opens`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): a lost delivery, with the build step not run again on the retry
- [`a_detach_whose_tenant_cant_be_checked_while_it_is_closed_isnt_kept`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): a database that can't be checked is an error, never "not built"
- [`a_record_detached_while_its_tenant_is_being_opened_keeps_it_closed_until_it_is_gone`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): another process detaches as the tenant opens
- [`a_record_detached_as_its_tenant_is_made_ready_never_opens_it_with_the_copy`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): the detach waits for the tenant to open
- [`a_record_attached_as_its_tenant_is_made_ready_waits_for_it_to_open`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): fails on PostgreSQL without the fix
- [`an_attachment_made_while_its_tenant_is_deleted_never_reaches_one_given_its_primary_key`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): another process attaches as the tenant is deleted; fails on MySQL without the fix
- [`a_tenant_migration_deployed_while_a_provisioning_waits_is_run_before_the_tenant_opens`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_failed_provisioning_keeps_its_database_until_it_is_cancelled_and_then_never_goes_on`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_provisioning_whose_run_is_cancelled_with_workflow_cancel_is_cancelled`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): and its database can be dropped
- [`a_provisioning_whose_run_is_cancelled_before_a_worker_picks_it_up_stays_cancelled`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): `provisioning:dispatch` starts no new run, even when the cancellation wasn't recorded as it happened
- [`a_provisioning_whose_run_is_cancelled_before_a_worker_picks_it_up_reads_as_cancelled`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_provisioning_recorded_as_cancelled_on_reading_says_when`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_provisioning_cancelled_before_a_worker_picks_it_up_stays_cancelled_once_its_run_is_pruned`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`provisioning_a_tenant_again_doesnt_start_what_was_cancelled_before_a_worker_picked_it_up`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_run_started_as_the_one_before_it_is_cancelled_doesnt_set_the_tenant_up`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): another process cancels the run as `provisioning:dispatch` starts a new one
- [`cancelling_a_provisioning_before_a_worker_picks_it_up_cancels_its_run`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_provisioning_found_cancelled_before_a_worker_picked_it_up_says_when`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_tenant_isnt_made_ready_by_a_run_cancelled_as_it_is_made_ready`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): another process cancels the run during the last step
- [`cancelling_a_provisioning_again_cancels_the_run_it_couldnt_cancel_before`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_tenant_is_set_up_with_its_workflow_runs_on_another_connection_to_the_central_database`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`cancelling_a_provisioning_in_a_transaction_that_rolls_back_leaves_its_run_going`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): workflow runs on a connection of their own
- [`retrying_a_provisioning_in_a_transaction_that_rolls_back_leaves_it_failed`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): workflow runs on a connection of their own
- [`retrying_a_run_still_waiting_under_an_old_recipe_version_retries_nothing`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`the_retry_command_retries_every_failed_provisioning_it_is_given_and_says_which_it_couldnt`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`the_dispatch_command_fails_without_provisioning`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_tenant_due_to_close_isnt_pruned_while_it_is_provisioned`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_provisioning_whose_run_was_pruned_is_recorded_as_stopped`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): never from inside a transaction
- [`a_rollout_whose_first_tenant_isnt_ready_stops_before_the_rest`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_tenant_provisioned_while_it_is_pruned_isnt_deleted_from_under_its_provisioning`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): another process provisions it between the prune's check and its delete
- [`a_tenant_provisioned_as_it_is_pruned_is_either_deleted_first_or_kept`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): inside the prune's transaction; fails on MySQL without the fix
- [`a_provisioning_cancelled_while_its_database_is_being_made_doesnt_get_it_back`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): another process cancels and cleans up as the worker is about to make the database
- [`a_database_made_as_its_provisioning_became_ready_meanwhile_is_kept`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_database_made_while_its_provisioning_cant_be_read_is_kept`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_step_whose_provisioning_became_ready_meanwhile_isnt_let_in_as_ordinary_work`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): a step is let in by its permit alone
- [`a_provisioning_copied_to_another_server_stops_before_it_builds_anything_there`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): the recorded place includes the server tenants are on
- [`a_tenant_given_another_database_while_it_is_set_up_stops_there`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`on_ready_runs_as_its_tenant_under_the_key_it_has_now`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): its query, built before it's awaited, still goes to the tenant
- [`an_on_ready_left_from_another_version_of_the_recipe_doesnt_run`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`an_on_ready_left_for_a_deleted_tenant_never_runs_as_one_whose_key_differs_only_in_case`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/text_keys.rs): fails on MySQL without the fix
- [`a_tenants_job_without_tenant_aware_cant_reach_another_tenants_provisioning`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`provisioning_reads_its_tenant_from_the_writer_when_a_replica_is_behind`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`adopting_reads_its_tenant_from_the_writer_when_a_replica_is_behind`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): a replica with the tenant at an old, built database never gets it adopted
- [`a_record_deleted_while_a_replica_is_behind_leaves_no_copy_in_a_tenant_attached_since`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_tenant_moved_as_it_is_adopted_is_never_opened_at_a_database_nothing_checked`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): to a database never built, and to a name no tenant may have
- [`a_ready_tenant_given_another_database_is_closed_until_it_is_checked_there`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): and `provisioning:adopt` reopens it there
- [`a_ready_tenant_moved_with_a_copy_that_should_be_gone_never_opens_with_it`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_record_detached_while_its_tenant_was_moved_away_is_gone_before_it_opens_back_home`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_detach_made_while_its_tenant_was_away_keeps_it_closed_back_home_even_undelivered`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): the copy's delivery after the commit never comes
- [`a_tenant_moved_back_home_as_it_is_let_in_is_never_paired_with_its_provisioning_from_before`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): another process detaches and moves it back between the reads
- [`a_record_detached_elsewhere_while_its_tenant_is_adopted_is_gone_before_it_opens`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): another process moves it home, detaches, and moves it back as it's checked
- [`a_record_detached_through_a_value_from_before_a_query_rename_keeps_its_tenant_closed`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): outside a transaction, with no tenant for the delivery to find
- [`a_detach_in_a_transaction_older_than_its_tenants_move_still_closes_it_back_home`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): fails on MySQL without the fix
- [`a_tenant_closed_after_a_transaction_began_isnt_let_in_by_it`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): fails on MySQL without the fix
- [`a_rename_from_a_value_loaded_before_another_rename_is_refused`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): two values loaded at once, and another process renaming as the first rename is followed
- [`a_rename_from_a_tenants_work_is_made_in_the_central_database_and_undone_there`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): one the model's hook refuses leaves the key and provisioning as they were
- [`a_rename_the_models_hook_undoes_renames_nothing`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_rename_follows_the_key_the_models_hook_gives`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_rename_whose_listener_fails_after_commit_is_still_followed_and_says_so`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): the value holds the renamed tenant
- [`a_rename_whose_model_hook_picks_a_deleted_tenants_key_never_opens_on_its_data`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_rename_the_models_hook_undoes_with_another_change_saves_that_change_and_no_key`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_rename_undone_by_the_hook_whose_listener_fails_after_commit_holds_what_was_saved`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_rename_inside_a_transaction_that_rolls_back_renames_nothing`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_rename_inside_a_transaction_leaves_a_listener_failing_after_commit_to_that_transaction`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_listener_inside_a_rename_finds_the_tenants_attachments_under_its_new_key`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): it detaches a record as the tenant is renamed
- [`a_listener_inside_a_rename_cant_run_as_the_tenant_under_a_key_the_hook_picked`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): the key a removed tenant's provisioning is recorded under
- [`a_rename_inside_another_renames_listener_doesnt_lift_its_guard`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): a second rename started by the first one's listener
- [`a_tenant_isnt_renamed_while_it_is_set_up_and_its_setup_carries_on`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_tenant_isnt_renamed_before_its_setup_starts_and_its_setup_carries_on`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_tenant_whose_run_was_cancelled_with_workflow_cancel_can_be_renamed_at_once`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_tenant_whose_setup_reads_as_cancelled_in_a_transaction_can_be_renamed_in_it`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_tenant_renamed_while_it_is_adopted_has_nothing_recorded_under_its_old_key`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): another process renames it as `provisioning:adopt` checks it
- [`a_tenant_moved_away_and_back_while_its_copies_are_put_right_isnt_opened_by_that_check`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): fails on PostgreSQL and MySQL without the fix
- [`an_on_ready_that_hadnt_run_never_runs_at_a_database_its_tenant_moved_to`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_tenant_read_from_a_replica_that_is_behind_its_move_never_has_its_old_database_rebuilt`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): `tenants:migrate-fresh` skips it
- [`provisioning_records_its_tenant_in_a_central_transaction_whatever_the_callers_default`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`provisioning_a_tenant_another_process_just_provisioned_returns_that_provisioning`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): PostgreSQL and MySQL
- [`provisioning_works_with_strict_mode_where_work_has_to_say_where_it_runs`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`the_dispatch_command_works_through_every_ready_tenant_in_batches_and_skips_finished_ones`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_run_saved_without_its_first_step_queued_is_woken_by_the_scheduled_recovery`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`tenants_check_fails_when_readiness_cant_be_read`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`provisioning_refuses_to_boot_where_it_cant_keep_tenants_closed`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs): including SQS FIFO queues named by a suffix or a full URL
- [`provisioning_isnt_offered_for_shared_tables_yet`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/rows.rs)

These run workers as separate operating system processes, and kill them partway through, as a crash or a deploy would. Each waits out the minute Laravel holds a dead worker's job and run:

- [`a_worker_killed_mid_step_leaves_the_tenant_closed_and_another_worker_finishes_it`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_worker_killed_in_on_ready_leaves_the_tenant_ready_and_on_ready_runs_again`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)
- [`a_signup_whose_process_dies_before_its_run_is_pushed_is_started_by_dispatch`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/provisioning.rs)

## Under load

The tests in [`tests/load.rs`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) put the guarantees above under pressure. Each one checks the exact rows every tenant sees, so a single stray query fails it.

| Test | What it does |
| --- | --- |
| [`a_crowd_of_tenants_on_a_few_connections_never_see_each_other`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | 16 tenants at once, with room for 3 open pools of 2 connections each, so pools are closed, reopened, and waited on throughout. Each tenant writes, reads, and spawns tasks. |
| [`tenants_on_many_threads_never_see_each_other`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | 12 tenants, each on a task of its own, on a runtime with 4 operating system threads, so their work runs truly in parallel rather than taking turns. |
| [`a_burst_of_work_on_one_tenant_checks_it_and_runs`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | 40 runs at once with `TENANCY_CHECK_INTERVAL=0`, so every run checks the tenant's database before it starts. |
| [`a_burst_on_a_tenant_whose_check_is_due_checks_it_once`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | 30 runs arrive when a tenant's check is due. Exactly one check runs, and the rest use its answer. |
| [`a_second_tenant_with_a_key_stops_every_run_of_it_at_once`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | 30 runs at once after a second row takes a tenant's key: every run of the key is refused, and other tenants carry on. |
| [`a_burst_of_requests_to_many_tenants_stays_apart`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | Requests to 6 tenants at once, by subdomain, path, and header, with streamed bodies, `Current<Tenant>`, central routes, unknown hosts, and the lookup cache on. |
| [`an_impersonation_token_redeemed_many_times_at_once_signs_in_once`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | 12 requests redeem one token at once. Exactly one signs in. |
| [`many_sign_ups_at_once_each_get_a_pending_tenant_of_their_own`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | 10 sign-ups race for 3 pending tenants. Each tenant goes to one sign-up. |
| [`workers_running_at_once_run_each_job_as_its_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | 3 queue workers at once drain jobs from 5 tenants and central. Each job runs once, as its tenant. |
| [`tenants_deleted_and_recreated_under_load_never_reach_each_other`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | Tenants are deleted and their keys reused, three times over, while their old work is still running. The old work fails instead of reading the new tenants' data. |
| [`a_tenant_renamed_under_load_keeps_its_work_to_itself`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | A tenant moves to another database while work runs as it and as another tenant. |
| [`with_a_wait_the_open_tenant_limit_holds_while_every_tenant_is_busy`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | 20 tenants at once, with `TENANCY_OPEN_TENANT_WAIT` and room for 5 pools of one connection. No more than 5 pools are ever open, and on PostgreSQL the server never has more connections than the budget. |
| [`with_a_wait_the_limit_holds_for_tenants_on_many_threads`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | 12 tenants on 4 threads race for room for 3 pools. No more than 3 are ever open. |
| [`work_that_waits_too_long_for_room_fails_and_the_busy_tenant_finishes`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | A tenant whose wait runs out gets a `503`, and the tenant using the only pool finishes undisturbed. |
| [`a_request_that_gets_no_room_says_only_to_try_again`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | That `503` carries a `Retry-After` header and nothing that names a tenant or the limit. |
| [`a_tenant_run_inside_another_tenants_work_never_waits_for_room`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | A tenant's work runs as another tenant, at a limit of one pool, without waiting for itself. |
| [`a_task_spawned_from_central_work_inside_a_tenants_work_never_waits_for_room`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | A task spawned from `tenancy::central` inside a tenant's work doesn't wait for the pool its own work holds. |
| [`work_waiting_to_open_a_tenants_pool_uses_it_once_other_work_has_opened_it`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | Two pieces of work for the same cold tenant share the pool the first opens, instead of the second waiting for room of its own. |
| [`work_for_one_cold_tenant_holds_room_for_one_pool_at_most`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | While one tenant's check is stalled, its other work holds no room, so another tenant gets the room that's left. |
| [`a_detached_task_that_skips_the_wait_keeps_its_parents_pool_held`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | A task that skips the wait keeps its parent's pool counted as in use until it ends, even after the parent's work returns. |
| [`a_wait_for_room_without_a_limit_stops_the_application`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/load.rs) | `TENANCY_OPEN_TENANT_WAIT` without `TENANCY_MAX_OPEN_TENANTS` refuses to start. |

## What the tests don't prove

Apart from the provisioning crash tests, the tests run in one process. Some things can't be shown that way, and some are left to your application:

- **Work in another process.** `drop_database()` closes the tenant's pools, and waits for their work, in the process that calls it. A worker or server in another process that is still running the deleted tenant's work keeps its own pools until that work ends, and with `TENANCY_LOOKUP_CACHE` on it can go on finding the deleted tenant for that long. Don't give a deleted tenant's key to a new tenant until its jobs and requests have finished everywhere, and `TENANCY_LOOKUP_CACHE` has passed.
- **A reused primary key.** Every guarantee about a later tenant given a deleted tenant's key holds for a tenant with another primary key. A new tenant given the same primary key and key as a deleted one can't be told apart from it, by the package or by anything else: a `Tenant` value kept from before acts on it, and a database the old tenant left can be handed to it without provisioning. Never give a primary key to a second tenant. See [A primary key is for good](/guide/tenants#a-primary-key-is-for-good).
- **Leftovers you named yourself.** The package's helpers put the tenant's primary key in their names, so a new tenant with a reused key starts clean. A cache key, file path, or channel you build from the tenant's key without them is shared with the next tenant given that key.
- **A worker's lease while the last step runs.** Laravel renews a workflow run's lease every 20 seconds while a step runs. The step that makes a tenant ready does its work on a task of its own, so that renewal isn't held up. Showing it takes a 20-second race in real time, so no test does: it was checked by hand.
- **Everything listed under [What's yours to do](/guide/isolation#what-s-yours-to-do).**
