//! Best-effort notifications for operators.

use std::time::Duration;

use futures_util::FutureExt;

use crate::tenant::Entry;

/// What happened to one selected tenant in `tenants:run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommandOutcome {
    /// The command returned a zero exit code.
    Completed,
    /// Provisioning was not ready, so the command did not run.
    Skipped,
    /// Binding failed, the command returned an error, or it exited with a nonzero code.
    Failed,
}

/// One tenant was selected for an attempt by `tenants:run`. Runs centrally before admission.
/// This is an observation, never a grant of access or a veto.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct TenantCommandStarting {
    /// Identifies one invocation across all of its selected tenants.
    pub batch_id: String,
    /// The registered command name.
    pub command: String,
    /// The key and primary key identify the selected tenant before it is rechecked.
    pub tenant_key: String,
    /// Primary key at selection.
    pub tenant_id: String,
}

pub(crate) async fn command_starting(tenant: &Entry, command: &str, batch: &str) {
    let event = TenantCommandStarting {
        batch_id: batch.to_owned(),
        command: command.to_owned(),
        tenant_key: tenant.key.clone(),
        tenant_id: tenant.id.clone(),
    };
    tracing::info!(target: "tenancy::command", batch_id=batch, tenant=log_key(tenant), command, "Tenant command starting");
    if !notify(event).await {
        tracing::warn!(target: "tenancy::command", batch_id=batch, tenant=log_key(tenant), command, "TenantCommandStarting listener failed");
    }
}

fn log_key(tenant: &Entry) -> &str {
    if crate::tenancy::is_key(&tenant.key) {
        &tenant.key
    } else {
        "<invalid>"
    }
}

// Reporting the outcome must never turn a successful command into one the operator retries.
async fn notify<E: Send + Sync + 'static>(event: E) -> bool {
    let dispatch = crate::scope::clean_central(async { laravel::event::dispatch(event).await });
    matches!(
        std::panic::AssertUnwindSafe(dispatch).catch_unwind().await,
        Ok(Ok(()))
    )
}

/// A `tenants:run` attempt ended. Dispatched centrally after the tenant scope exits.
///
/// This in-process notification has no retry or delivery guarantee. Arguments, error text,
/// connection details and command output are deliberately excluded.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct TenantCommandFinished {
    /// Identifies one invocation across all of its selected tenants.
    pub batch_id: String,
    /// The registered command name.
    pub command: String,
    /// The selected tenant's key at the start of this batch.
    pub tenant_key: String,
    /// Its primary key, which distinguishes a later tenant given the same key.
    pub tenant_id: String,
    /// Whether the attempt completed, was skipped or failed.
    pub outcome: CommandOutcome,
    /// Includes admission and binding, excludes listeners.
    pub elapsed: Duration,
}

pub(crate) async fn command_finished(
    tenant: &Entry,
    command: &str,
    batch: &str,
    outcome: CommandOutcome,
    elapsed: Duration,
) {
    let event = TenantCommandFinished {
        batch_id: batch.to_owned(),
        command: command.to_owned(),
        tenant_key: tenant.key.clone(),
        tenant_id: tenant.id.clone(),
        outcome,
        elapsed,
    };
    let key = log_key(tenant);
    let elapsed_ms = elapsed.as_millis() as u64;
    if outcome == CommandOutcome::Failed {
        tracing::warn!(target: "tenancy::command", batch_id=batch, tenant=key, command, elapsed_ms, ?outcome, "Tenant command failed");
    } else {
        tracing::info!(target: "tenancy::command", batch_id=batch, tenant=key, command, elapsed_ms, ?outcome, "Tenant command finished");
    }

    if !notify(event).await {
        tracing::warn!(target: "tenancy::command", batch_id=batch, tenant=key, command, "TenantCommandFinished listener failed");
    }
}

/// One explicitly requested disk scan finished. Runs centrally after leaving the tenant.
/// A partial count is never a usable quota or billing total.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct TenantDiskScanFinished {
    /// The key used for this scan.
    pub tenant_key: String,
    /// The tenant's primary key at the time of the scan.
    pub tenant_id: String,
    /// Configured disk name, without a path or URL.
    pub disk: String,
    /// How much of the requested scan was measured.
    pub status: super::DiskScanStatus,
    /// Files seen, when available.
    pub files: Option<u64>,
    /// Bytes counted, when available.
    pub bytes: Option<u64>,
    /// Why a count is missing or partial.
    pub reason: Option<super::DiskScanGap>,
}

pub(crate) async fn disk_scanned(tenant: &Entry, disks: &[crate::storage::DiskUsage]) {
    for (index, disk) in disks.iter().enumerate() {
        // Distinguish disks without logging operator-supplied names or storage locations.
        let disk_number = index + 1;
        let event = TenantDiskScanFinished {
            tenant_key: tenant.key.clone(),
            tenant_id: tenant.id.clone(),
            disk: disk.disk.clone(),
            files: disk.files,
            bytes: disk.bytes,
            status: disk.status,
            reason: disk.reason,
        };
        tracing::info!(target: "tenancy::storage", tenant=log_key(tenant), disk_number, status=?disk.status, reason=?disk.reason, files=disk.files, bytes=disk.bytes, "Tenant disk scan finished");
        if !notify(event).await {
            tracing::warn!(target: "tenancy::storage", tenant=log_key(tenant), disk_number, "TenantDiskScanFinished listener failed");
        }
    }
}

/// A named migration run ended and its journal was read successfully.
/// Counts cover the entire rollout, including earlier runs. A stopped rollout can still need work.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct MigrationRolloutStopped {
    /// Operator-supplied name of the rollout.
    pub rollout: String,
    /// Whether a pause stopped this run before it could start another tenant.
    pub paused: bool,
    /// Tenants whose migrations succeeded.
    pub migrated: usize,
    /// Tenants that have yet to start.
    pub waiting: usize,
    /// Tenants skipped because provisioning was incomplete.
    pub skipped: usize,
    /// Tenants with a recorded failure.
    pub failed: usize,
    /// Tenants that started but have no recorded outcome.
    pub interrupted: usize,
}

pub(crate) async fn rollout_stopped(event: MigrationRolloutStopped) {
    let MigrationRolloutStopped {
        ref rollout,
        paused,
        migrated,
        waiting,
        skipped,
        failed,
        interrupted,
    } = event;
    if failed + interrupted > 0 {
        tracing::warn!(target: "tenancy::migration", rollout, paused, migrated, waiting, skipped, failed, interrupted, "Tenant rollout needs attention");
    } else {
        tracing::info!(target: "tenancy::migration", rollout, paused, migrated, waiting, skipped, failed, interrupted, "Tenant rollout stopped");
    }
    let rollout = rollout.clone();
    if !notify(event).await {
        tracing::warn!(target: "tenancy::migration", rollout, "MigrationRolloutStopped listener failed");
    }
}
