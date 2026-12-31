# Events and logging

Use a lifecycle event to trigger work that must survive a restart. Use a console event to update a dashboard or measure a batch. Both use Laravel's event dispatcher.

## Choosing a hook

| When | Event in `tenancy::events` | Delivery |
| --- | --- | --- |
| A tenant becomes ready or its teardown finishes | [`TenantReady`, `TenantDeprovisioned`](/guide/tenants#tenantready) | Saved centrally and delivered at least once. Deduplicate by `event.id()`. |
| A database changes | [`DatabaseCreated`, `DatabaseMigrated`, `DatabaseDropped`](/guide/tenants#events) | Follows transaction rules. No database events for shared rows. |
| Maintenance changes | [`MaintenanceModeEnabled`, `MaintenanceModeDisabled`](/guide/tenants#maintenance-mode) | Once the change commits. |
| An impersonated visit starts or explicitly ends | [`ImpersonationSignedIn`, `ImpersonationEnded`](/guide/impersonation#ending-a-visit) | After the action. A session that expires has no end notification. |
| A registered command is about to run | `TenantCommandStarting` | Before checking the selected tenant again. A listener cannot approve or veto the attempt. |
| A registered command returns | `TenantCommandFinished` | After leaving tenant scope, including admission failures and skips. |
| A named migration run stops | `MigrationRolloutStopped` | After reading the saved progress and releasing the locks. Counts cover the whole rollout. `paused` means the pause prevented another tenant from starting. A request during the last migration can still end in completion. |
| A requested disk scan returns | `TenantDiskScanFinished` | Once per attempted disk per tenant. No event for a tenant the checker could not enter. |

The last four are **best effort**. Register ordinary in-process listeners. Each dispatch runs in a fresh central context, without inheriting the caller’s request, transaction or context values. A listener error is logged and can stop later listeners for that event. It cannot turn a successful operation into a failure. Keep listeners short. The command waits for them.

These notifications have no queue payload, retry or `run` method. A crash or cancellation can leave a start without a finish. Use the [rollout status](/guide/commands#rolling-a-migration-out-in-stages) to recover a migration. Use a durable application record for billing or a required audit trail.

## Following a batch

```rust
use laravel::event::{Event, listener};
use tenancy::events::{CommandOutcome, TenantCommandFinished};

#[listener]
pub async fn record_failure(event: Event<TenantCommandFinished>) {
    if event.outcome == CommandOutcome::Failed {
        tracing::warn!(
            batch_id = %event.batch_id,
            tenant = %event.tenant_key,
            command = %event.command,
            "Review the failed tenant command"
        );
    }
}
```

The two command events share `batch_id`, `command`, `tenant_key` and `tenant_id`. The finish adds `elapsed` and `outcome`. A zero exit code is `Completed`, even if an isolated command found another copy running. An unready tenant is `Skipped`. A failed check, error or nonzero exit code is `Failed`. A tenant never attempted after `--stop-on-failure` produces neither event.

Treat a key as a label. A new tenant can inherit it. Reload the tenant by primary key and check the current key, destination and permissions before acting. Never store the last tenant in a process global.

## Structured logs

Enable these targets in your application's `tracing` subscriber. Normal outcomes use info. Failures that need attention and failed observers use warn.

| Target | Fields to follow |
| --- | --- |
| `tenancy::command` | `batch_id`, `tenant`, `command` and, at completion, `elapsed_ms` and `outcome` |
| `tenancy::migration` | `rollout`, `paused`, `migrated`, `waiting`, `skipped`, `failed`, `interrupted` |
| `tenancy::storage` | `tenant`, `disk_number`, `status`, `reason`, and the file and byte counts when available. The number starts at 1 in the order of distinct `--disk` options. Only the typed event names the disk. |
| `tenancy::lifecycle` | `operation_id`, `event`, `tenant` when known, `attempts` and `outcome` |

For delivery, `Delivered` means the listener result was recorded. `Failed` means another attempt is due, possibly after the lease expires. `TakenOver` means a different worker owns the outcome. Queued listener completion is separate from successful dispatch.

These entries omit command arguments, file paths, connection strings, session contents and exception messages. Laravel's exception reporter, application listeners and console output are separate. Redact those at the destination and restrict log access. Tenant keys and rollout names are visible to operators. Keep secrets out of both.
