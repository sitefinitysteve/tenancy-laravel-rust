# Tenancy performance and feature plan

The 0.29.0 draft includes the five features below, two cache improvements and eight Lean models. Bulk sync, idle connection tuning, cold-tenant optimization and a hosted Cloud benchmark remain future work. The [platform guide](../docs/guide/platforms.md) lists current support.

## Rules for every change

Bind each operation to the original tenant key and primary key. Recheck after a wait and again when delayed work runs. Refuse missing, stale or conflicting ownership. Keep central work explicit. No shared connection, singleton or process setting may carry the last tenant into the next request.

Run two tenants and central concurrently with the same logical names and different sentinel values. Assert exactly what each saw and which records changed. Include deletion, key reuse with a new ID, cancellation, a second process and a retry. Test successful reads as well as refused operations. Repeat the relevant suites on Laravel Rust 0.7.0 and the newest supported 0.7 release.

## Performance

| Change | What to measure | What has to pass |
| --- | --- | --- |
| Redis batch reads, in this patch | Time `cache::many` for 1, 8, 64 and 129 keys. Record p50 and p95. Check one node and a cluster. | Exact results for 0, 1, 63, 64, 65, 128 and 129 keys, including misses and duplicates. An error in a later batch fails the call. Polling under another owner remains an error. |
| Lookup cleanup, in this patch | Measure 5,000 insertions separately from 5,000 HTTP requests. Also measure sustained churn near 10,000 names. | Expired entries never answer. A deletion during lookup prevents repopulation. The cache stays bounded and keeps fresh entries when removing expired ones makes enough room. |
| Bulk resource sync | Count database round trips and time reconciliation of 1, 200 and 2,000 copies, including missing and unchanged records. Batch by tenant and respect backend parameter limits. | Compare every copy and attachment with the single-record path. Use `same_id` with the actual ULID flag. Check mixed-case ULIDs, ULID-shaped text IDs and case-sensitive text keys on each backend. Use recorded IDs when writing back. Retry after a crash between tenant and central commits. Keep old queued jobs readable. |
| Idle database connections | Try an opt-in timeout on tenant pools only. Measure actual server sessions, reconnect latency and request errors after bursts and quiet periods. | The default stays unchanged. Active work and administrative sessions survive. A reconnect must revalidate ownership. Count pools and sessions separately. |
| Cold tenants | Reuse a check connection only when destination and credentials match. Count connections, checks and p95 time for 50 simultaneous requests to one cold tenant alongside a warm one. | Preserve the full validation order and error diagnostics. Never register a pool until all checks pass. A concurrent drop, teardown or distrust wins. A warm tenant keeps serving requests. |

Bulk sync must stay experimental until mixed-case IDs and retry behavior pass. Run database and schema tests on PostgreSQL, database tests on SQLite and MySQL, and the non-superuser rows suite where applicable. Exercise PostgreSQL mixed isolation with two servers. Shared rows do not have per-tenant pools or separate copies to sync.

For a Cloud trial, use a disposable environment with the same region, replica count, plan sizes and dataset for both builds. Alternate versions for at least five pairs. Record request p50, p95 and p99, errors, CPU, queue age, database sessions and cache network latency. Include large cache values on a slow link. Smaller reads may be needed when many replies share one response timeout. Keep wall-clock thresholds out of CI. Reject any wrong-owner result, missing work or new error regardless of speed.

## Features in 0.29.0

| API | Test coverage | Deployment boundary |
| --- | --- | --- |
| [`Tenants::only_open`](../src/console.rs) | [Command tests](../tests/commands.rs) cover unavailable databases, an explicit hold and a status change during a wait. [Provisioning tests](../tests/provisioning.rs) cover unready tenants. | Recheck application-specific conditions when queued work runs. |
| [`mail::message`](../src/mail.rs) | [Mail tests](../tests/tenant_services.rs) render distinct messages concurrently, reject unauthorized identities and run delayed work across a settings update and key reuse. | The caller must approve both addresses against independent records. The application delivers the resulting message. |
| [Public slugs](../src/slugs.rs) | [HTTP tests](../tests/tenant_services.rs) exercise competing claims, rollback, header agreement, old links and deletion with key reuse. | Requires a central migration and separate subdomain namespace. Retired names stay reserved. |
| [Scoped disks](../src/storage.rs) | [Disk tests](../tests/tenant_services.rs) check same-name files, traversal, a cancelled stream, copies, lists, deletes and cross-scope use. | The tests use Laravel's fake disk. Configure and test the deployment's real storage and URL signing. |
| [`tenants:check --resources`](../src/check.rs) | [Diagnostics](../tests/check.rs) preserve default JSON, report missing data and leave absent databases absent. [Rows tests](../tests/rows.rs) exclude per-tenant storage and server sessions. | Server permissions and backend metadata vary. Local counts cannot see another process. |

## Proofs to extend

The [isolation proofs](../proofs/README.md) now cover owner selection, the check on every poll and lookup invalidation. Next, model how a live request establishes the trusted connection and identity inputs. Evaluate [Aeneas](https://aeneasverif.github.io/) on a small pure Rust function before making any claim about automatically verified source. Keep database, process and backend tests even if that succeeds.

## Laravel Rust API review

Reviewed against the installed Laravel Rust 0.7.0 sources. The examples below show the choices made for the draft.

### Keep

- Keep `tenants.only_open().for_each(eligible, work)`. A named scheduling constraint follows `laravel-rust-schedule/src/schedule/task.rs`, `Task::without_overlapping`. Maintenance commands retain the original selector.
- Keep `tenancy::storage::disk("s3")?.put(name, bytes).await?`. The call matches `laravel-rust-http/src/storage.rs`, `disk`, and `src/storage/disk.rs`, `Disk::put`. The wrapper owns the scope check and never exposes the inner handle.
- Keep `tenants:check --resources --json` next to the existing `--require-migrated` in [commands.rs](../src/commands.rs). It uses a Laravel console option and preserves the ordinary output.

### Tweak

[Mail](../src/mail.rs) changed from the proposed `let sender = tenancy::mail::identity().await?` to `let message = tenancy::mail::message(approve).await?`. Apply the approved pair together. This follows `Message::from` and `Message::reply_to` in `laravel-rust-notifications/src/mail/message.rs`. The approval callback receives the bound ID. [Tenant settings](../docs/guide/tenants.md#mail-identity) and the [queued tests](../tests/tenant_services.rs) show the execution-time behavior.

### Rethink

For a change of address, use `tenant.set_public_slug("north").await?` in place of `tenant.rename("north").await?`. The latter still changes the internal key. Laravel Rust uses explicit host routing in `laravel-rust-http/src/routing`, `Router::domain`. [Identification](../docs/guide/identification.md#editable-public-slugs) reserves a separate subdomain namespace. [Slug tests](../tests/tenant_services.rs) keep the stable key and refuse retired addresses. No existing application call requires an upgrade edit.

The biggest improvements were to preserve the existing selector, approve addresses together and keep public addresses separate from internal identity.
