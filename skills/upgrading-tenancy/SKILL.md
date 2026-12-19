---
name: upgrading-tenancy
description: Upgrade tenancy-laravel-rust in a Laravel Rust application to a specific or latest release. Apply version-matched changes in order and verify tenant isolation.
---

# Upgrade tenancy

Work from the app root. Use only disposable local or test services. Never edit `.env`, print credentials, run against staging or production, or move live files. Keep data conversions and deployment commands separate from code changes.

## Record the starting point

Read the app instructions, `Cargo.toml` (including workspace dependencies) and `Cargo.lock`. Record the resolved tenancy and Laravel versions before changing either. Use the app's dependency graph to disambiguate multiple versions. A manifest range alone doesn't tell you where to start.

```sh
cargo metadata --locked --format-version 1 | jq -r '.packages[] | select(.name=="tenancy-laravel-rust" or .name=="laravel-rust") | [.name,.version,(.manifest_path | rtrimstr("Cargo.toml"))] | @tsv'
```

If the starting version is unknown, recover it from the deployed lockfile or ask. Identify the isolation mode, backend, tenant key and primary key type, enabled features and app verification commands.

## Resolve the target

1. Use the requested version, otherwise the latest stable release. Run `cargo info tenancy-laravel-rust` outside the project to avoid the app's lockfile. Append `@<version>` for a specific target. Inspect the target manifest for framework and Rust requirements. Respect path, git and workspace overrides. Resolve any source change with the developer. Never silently downgrade.
2. Update the dependency requirement, keeping its alias, features and default-feature choices. Run `cargo update -p tenancy-laravel-rust`. For an exact target add `--precise <version>`. If the target needs a new Laravel minor, update both requirements together, preserving database features, and update both packages with `cargo update -p laravel-rust -p tenancy-laravel-rust`. Check the lockfile diff and confirm the actual target.
3. Rerun the metadata command. Read the **new** tenancy crate's `docs/guide/upgrade.md` in full and `docs/guide/upgrade-with-an-agent.md` for the matching searches and examples. If guides aren't bundled, use `https://github.com/sitefinitysteve/tenancy-laravel-rust/tree/v<VERSION>/docs/guide` for that exact release. Check any conflicting examples against the resolved source. Use the installed Laravel crate's `docs/upgrade.md` for framework changes. If the guides don't cover the whole interval, check the missing releases' tagged notes. Stop and report any unresolved gap.

## Apply changes oldest first

Make a checklist of every section newer than the recorded start through the resolved target, including sections without a prompt. Compare versions numerically. For 0.14 to 0.20, process 0.15, 0.16, 0.17, 0.18, 0.19 and 0.20. Use each prompt's migration steps against the app. Keep the final dependency versions in place when an older prompt shows an intermediate bump.

- At each framework boundary apply Laravel's corresponding changes first, including both central and tenant migrations. Check app code, tests, frontend, CI, deployment scripts, app docs and local skill examples. Record each change or why it doesn't apply.
- Write forward migrations for applicable data changes. Distinguish actual ULIDs from text keys. Plan any storage moves, queue or workflow drains and one-time operations in deployment order. For pre-0.17 databases or schemas, require verified ownership before `tenants:adopt`. Never automate blanket adoption on deploy. Leave live operations to the operator.
- When crossing 0.19, require every unfinished workflow run (pending, delayed, waiting, running or holding a claimed token) to finish or be cancelled before the upgraded app takes workflow traffic; there's no safe way to keep them. Scoped lookups will not find older runs without the new owner attribute. Central tokens are now prefixed `central:`, so hand-written central tokens must use `tenancy::workflow::token`. If the tenant model's primary key is text that can hold capitals, plan the storage move with writers stopped through cutover, including deleted tenants' leftover directories and Redis keys without expiry. Build and await `tenancy::workflow::start`, `find` and `waiting_for` as the same tenant. Use `tenancy::workflow::PendingStart` and leave `tenant` and `tenancy.owner` to the package.
- For 0.19 also check incomplete job context and signed links built on a central domain, which must now point at a route behind `IdentifyTenantByPath` outside the `api` group, or in the `api` group with `TENANCY_HEADER` or `TENANCY_ORIGIN` set. Flag catch-alls and fallbacks outside both groups that overlap tenant-signed paths: those links are now refused. Set `TENANCY_STRICT=true` in `.env.example` and tests. Wrap central command and schedule queries in `tenancy::central`. Give all app jobs `TenantAware`, including central jobs, and wrap central dispatches from tenant work in `tenancy::central`. Wrap querying workflow steps in `tenancy::queue::as_tenant`. Pass `--database <central connection>` to central `migrate` and `db:seed` in scripts, CI and instructions. On MySQL or MariaDB with `tenancy::sync::tables!()`, add the central migration from the upgrade guide that gives `tenant_resources` the `utf8mb4_bin` collation, and tell the human to run it; `tenants:check` fails with `attachments-ignore-case` until it has. Don't turn on 0.19's optional provisioning during the upgrade. If the app already calls `provision_with`, every existing tenant must be adopted with `provisioning:adopt` before the new version takes traffic.
- When crossing 0.20, update every listener of the five database and maintenance events (no generic, `event.run(..)`, `event.migrations()`, reload the model by `tenant_id()`), check maintenance and `claim_pending` methods write through the model's connection, add the `tenancy::lifecycle::tables!()` central migration when the provider uses provisioning, pending tenants, closing or deprovisioning, flag `deleting` hooks or `Deleted` listeners that read a closing tenant's database, and check SQS or Laravel Cloud overflow stores. Don't switch `CACHE_STORE` unasked: list unique, debounced and memoized cache uses for the developer. The deploy must stop every 0.19 process, run central migrations with the 0.20 build and provider options, pass `tenants:check`, then start everything; 0.19 and 0.20 processes must never run at once.
- Recheck the target's `isolation.md` and linked feature pages. Add regression tests for changed boundaries using `testing.md`. Assert distinct tenant and central results through requests, `run` and a queued job. Keep existing isolation assertions intact.

## Verify and report

Run `cargo fmt`, `cargo build`, `cargo clippy --all-targets`, `cargo test` and any affected frontend checks. Run `laravel tenants:check --json` where supported on a migrated local fixture with tenants. Inspect every finding, including `strict-off` even if the exit code is zero. Fix upgrade regressions and rerun affected checks.

Report both version pairs, changed files, the per-release checklist, backend and test results, warnings, skipped checks and unresolved risks. Give ordered pre-deploy, migration and post-deploy steps, including environment settings still needed on every server. Distinguish work you ran from work left to the operator.
