# Introduction

Tenancy for Laravel Rust is a package that adds multi-tenancy to a [Laravel Rust](https://laravel.com/rust/docs) application. You add the crate, register its service provider, and your application can serve many tenants from one process, each with its own database.

::: warning Early days
Laravel Rust is in beta, and so is this package. These docs are written alongside the code, and a page only appears here once what it describes works and is tested. Multi-database tenancy with subdomain identification works today. [Coming from stancl/tenancy](/guide/coming-from-stancl#not-here-yet) lists what doesn't exist yet.
:::

## Where it comes from

The ideas come from [Tenancy for Laravel](https://tenancyforlaravel.com) by Samuel Štancl and its contributors, which has solved multi-tenancy for Laravel PHP applications for years. If you have used it, most of what you know still applies: tenants, identification, central and tenant routes, tenant migrations.

It is not a port. A PHP process handles one request at a time, so Tenancy for Laravel can switch the application over to a tenant and switch it back afterwards. A Laravel Rust server handles many requests at once on the same threads, so there is nothing safe to switch. Here, tenancy is a scope around a piece of work: the work runs as a tenant, and when it finishes, however it finishes, the scope is gone.

## Not an official package

This is a community package. It is not made by the Laravel team, and it is not affiliated with Laravel or with Tenancy for Laravel.
