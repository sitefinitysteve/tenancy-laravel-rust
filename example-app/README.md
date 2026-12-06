# Example app

A Laravel for Rust application that uses this repository's tenancy package. It shows the package doing the work a real multi-tenant app needs, and its tests check that no tenant ever sees another's data:

- **A database per tenant.** Each tenant's dashboard, at `/{tenant}/dashboard`, reads only its own database and says which one it read.
- **Members synced from central users.** Users sign in once, centrally. Each tenant they belong to keeps a copy of their name and email in its `members` table, with a role of its own, and the copies follow every change to the user. See [Syncing resources](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/syncing).
- **New workspaces.** Any user can create a tenant from the picker in the sidebar. Its address is checked with the `TenantKey` rule, which refuses names the package and the app keep for themselves.
- **Workspaces built ahead of time.** `laravel tenants:pending-create` builds pending tenants, and a new workspace claims one. Each keeps its database name in a `database` column (`Database::column`), so the name stays put when the tenant is renamed.
- **Queued exports.** A `TenantAware` job writes the tenant's projects to a CSV file in the tenant's own folder of the storage disk, and only the tenant's members can download it.
- **Impersonation.** An admin signs in as a tenant's member from the **Support** page, with a single-use token that only that tenant accepts.
- **Relations loaded with the tenant.** `find_with` loads the user who created each tenant, so a tenant's dashboard shows it without another query.
- **Maintenance mode.** `laravel tenants:down --tenant globex` closes one tenant and leaves the others open.

To set it up, run it and test it, see [Running the example app](../CONTRIBUTING.md#running-the-example-app).

## License

Laravel for Rust is open-sourced software licensed under the [MIT license](https://opensource.org/licenses/MIT).
