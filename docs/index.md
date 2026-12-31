# Introduction

Tenancy for Laravel Rust adds multi-tenancy to a [Laravel Rust](https://laravel.com/rust/docs) application. Add the crate, register its service provider, and a single process can serve many tenants, each with its own database. A request or job stays bound to one tenant for its entire [scope](/guide/running-as-a-tenant).

::: warning Early days
Laravel Rust is in beta, and so is this package. These docs are written alongside the code, and a page only appears here once the feature it describes works and has tests. You can [identify tenants](/guide/identification#supported-tenant-identification-methods) by subdomain, custom domain, URL path, or API headers. See [Coming from stancl/tenancy (PHP)](/guide/coming-from-stancl#not-here-yet) for what is still missing.
:::

## Not an official package

This is a community package. It is not built by the Laravel team, and it is not affiliated with Laravel or Tenancy for Laravel.
