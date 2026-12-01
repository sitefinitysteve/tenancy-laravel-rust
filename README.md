<p align="center"><a href="https://laravel.com/rust" target="_blank"><img src="https://raw.githubusercontent.com/laravel/art/master/logo-lockup/5%20SVG/2%20CMYK/1%20Full%20Color/laravel-logolockup-cmyk-red.svg" width="400" alt="Laravel Logo"></a></p>

# Tenancy for Laravel Rust

Multi-tenancy for [Laravel Rust](https://laravel.com/rust/docs) applications, as a package you add to an existing app.

> [!IMPORTANT]
> This is a community package. It is **not an official Laravel package**, it is not made by the Laravel team, and it is not affiliated with Laravel or with Tenancy for Laravel. The Laravel name and logo belong to Laravel Holdings Inc. and are used here only to say which framework this package is for.

> [!WARNING]
> Work in progress. Laravel Rust is in beta and this package does not have a usable release yet. The repository currently holds the project skeleton, the docs site, and the stock application the package is tested against.

## Where the ideas come from

This package is inspired by [Tenancy for Laravel](https://tenancyforlaravel.com) ([stancl/tenancy](https://github.com/archtechx/tenancy)) by Samuel Štancl and its contributors, and in particular by the ideas in its version 4. That project has solved multi-tenancy for Laravel PHP for years, and the concepts here will be familiar if you have used it: tenants, tenant identification, central and tenant routes, tenant migrations.

It is not a port. A PHP process handles one request at a time, so Tenancy for Laravel can switch the application over to a tenant and switch it back afterwards. A Laravel Rust server handles many requests at once on the same threads, so there is nothing safe to switch. Here, tenancy is a scope around a piece of work: the work runs as a tenant, and when it finishes, however it finishes, the scope is gone.

## What is in this repository

| Path | What it is |
| --- | --- |
| `docs/` | The documentation site (VitePress). Run `npm install` then `npm run dev` inside it. |
| `example-app/` | A stock application made with `laravel new example-app --rust`. The package is installed into it to prove it works in a real app. |

The package's own source will live at the repository root.

## License

MIT. See [LICENSE](LICENSE).
