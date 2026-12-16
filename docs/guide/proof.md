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
- [`a_tenants_signed_link_never_runs_centrally`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/signed.rs): brought to a central route, it can't read central data
- [`a_route_cant_take_a_signed_links_tenant_for_its_own`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/signed.rs)
- [`each_tenant_has_settings_of_its_own`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/settings.rs)
- [`work_running_as_a_tenant_reads_its_own_settings`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/settings.rs)
- [`a_later_tenant_given_a_deleted_tenants_key_never_sees_its_settings`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/settings.rs)
- [`a_deleted_tenants_settings_go_with_it`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/settings.rs): a handle kept from before can't write them back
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
- [`tenants_run_takes_an_isolated_commands_lock_for_each_tenant_apart`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/commands.rs)
- [`two_tenants_given_one_database_fail_the_check`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`a_database_no_tenant_has_and_missing_migrations_are_warned_about`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)
- [`the_check_changes_nothing`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs): not even an empty SQLite file
- [`settings_no_tenant_owns_are_warned_about`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/check.rs)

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
- [`a_tenant_finds_only_its_own_workflow_runs`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/isolation.rs)
- [`attaching_a_record_copies_it_into_that_tenant_alone`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs)
- [`a_records_changes_reach_every_attached_tenant_and_no_other`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs)
- [`a_rolled_back_write_never_reaches_a_tenant`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs)
- [`syncing_from_inside_another_tenant_reaches_only_the_tenant_it_names`](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/sync.rs)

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

The tests run in one process. Some things can't be shown that way, and some are left to your application:

- **Work in another process.** `drop_database()` closes the tenant's pools, and waits for their work, in the process that calls it. A worker or server in another process that is still running the deleted tenant's work keeps its own pools until that work ends, and with `TENANCY_LOOKUP_CACHE` on it can go on finding the deleted tenant for that long. Don't give a deleted tenant's key to a new tenant until its jobs and requests have finished everywhere, and `TENANCY_LOOKUP_CACHE` has passed.
- **Leftovers you named yourself.** The package's helpers put the tenant's primary key in their names, so a new tenant with a reused key starts clean. A cache key, file path, or channel you build from the tenant's key without them is shared with the next tenant given that key.
- **Everything listed under [What's yours to do](/guide/isolation#what-s-yours-to-do).**
