# Introduction

Tenancy for Laravel Rust adds multi-tenancy to a [Laravel Rust](https://laravel.com/rust/docs) application. Add the crate, register its service provider, and a single process can serve many tenants, each with its own database.

::: warning Early days
Laravel Rust is in beta, and so is this package. These docs are written alongside the code, and a page only appears here once the feature it describes works and has tests. Multi-database tenancy with subdomain identification works today. See [Coming from stancl/tenancy](/guide/coming-from-stancl#not-here-yet) for what is still missing.
:::

## Where it comes from

The design draws from [Tenancy for Laravel](https://tenancyforlaravel.com) by Samuel Štancl and its contributors, which has powered multi-tenant Laravel PHP apps for years. If you have used it before, the core concepts will feel familiar: tenants, identification, central and tenant routes, and tenant migrations.

It is not a direct port. A PHP process handles one request at a time, so Tenancy for Laravel can switch the application over to a tenant and switch it back when the request ends. A Laravel Rust server handles many requests concurrently on the same threads, so switching global state is unsafe. Here, tenancy is a scope around a piece of work: the work runs bound to one tenant, and when it finishes (whether it succeeds, errors, or is cancelled), the scope ends with it.

## Not an official package

This is a community package. It is not built by the Laravel team, and it is not affiliated with Laravel or Tenancy for Laravel.
