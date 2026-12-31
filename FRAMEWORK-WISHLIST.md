# What multi-tenant apps need from Laravel Rust

<!-- Rendered at https://sitefinitysteve.github.io/tenancy-laravel-rust/wishlist. The page reads this file. -->

This list tracks Laravel features that multi-tenant apps use, checked against Laravel Rust `0.7.0` on 26 December 2026. Shipped items keep their numbers so earlier links still work. Separate packages are listed at the end.

### 1. Translations (`__()`, `lang/` files)

<!-- tier: blocker · status: landed -->

Laravel Rust 0.5 loads JSON files from `lang/`. Use `laravel::lang::get!` for translated text and `laravel::lang::set_locale` to choose the language for the current work.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Translation/Translator.php

### 2. Localized validation messages

<!-- tier: blocker · status: landed -->

Laravel Rust 0.5 translates validation messages in the current locale, including messages from custom rules such as `tenancy::validation::TenantKey`.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Translation/lang/en/validation.php

### 3. Soft deletes (`SoftDeletes`)

<!-- tier: blocker · status: planned -->

Most SaaS apps let users undo a delete, and deleted rows have to stay out of every query and route binding
automatically. Laravel Rust has the `soft_deletes` migration helpers without the model side (the default
`deleted_at IS NULL` filter, `with_trashed`, `restore`, `force_delete`).

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Database/Eloquent/SoftDeletes.php

### 4. Multiple session auth guards

<!-- tier: blocker · status: open -->

It's common for one app to sign in different kinds of user side by side: the customer's team, platform
admins, and end customers in a separate portal, each with its own model and broadcast channel auth. Laravel
Rust supports one session guard for one user model, so the second and third have to be hand-rolled.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Auth/AuthManager.php

### 5. The `database` notification channel

<!-- tier: blocker · status: open -->

The in-app notification bell reads notifications stored in the database. Laravel Rust ships mail, SMS and
Slack channels, so every app needs to build the `database` channel and its table itself.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Notifications/Channels/DatabaseChannel.php

### 6. Global worker hooks around queued jobs (`JobProcessing`, `Queue::before`, `Queue::createPayloadUsing`)

<!-- tier: blocker · status: open -->

Laravel Rust already carries `laravel::context` values into queued job payloads, which covers half of
multi-tenant queueing. What's missing is a worker-side hook that runs before every job starts and cleans up
after. Job middleware is per job, and `laravel::queue::events` only fires `JobProcessed` and `JobFailed`, so
there's no way to switch to the right tenant's database or schema before framework-owned jobs (queued mail,
queued notifications, search syncs) run.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Queue/Events/JobProcessing.php
https://github.com/laravel/framework/blob/13.x/src/Illuminate/Queue/QueueManager.php
https://github.com/laravel/framework/blob/13.x/src/Illuminate/Queue/Queue.php

### 7. Mail lifecycle events (`MessageSending`, `MessageSent`)

<!-- tier: big · status: open -->

Before an email leaves, apps commonly redirect or block it on staging so test mail never reaches real
customers, and add default tags. After delivery they write a sent-mail log. Laravel Rust has no mail events,
so framework-sent mail bypasses those checks unless every send goes through a wrapper.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Mail/Events/MessageSending.php
https://github.com/laravel/framework/blob/13.x/src/Illuminate/Mail/Events/MessageSent.php

### 8. Overriding the root URL outside a web request (`URL::useOrigin`, `URL::forceRootUrl`)

<!-- tier: big · status: open -->

Queued jobs and console commands send emails with regular and signed links (email verification, download
links, unsubscribe links) that have to point at the tenant's own host, like `tenant.example.com`. Outside a
request, `url::to`, `route!` and `signed_route` fall back to `APP_URL`, with no way to pin a different origin
for routes that aren't in a single wildcard domain group.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Routing/UrlGenerator.php

### 9. Locale-aware number, currency and date formatting

<!-- tier: big · status: open -->

`$1,234.56` is `1.234,56 $` or `1 234,56 $` depending on the locale, and month names change by language. In
PHP that's `Number::format`, `Number::currency`, `Number::percentage` and Carbon's `isoFormat`. Laravel Rust
has no `Number` helper, and `laravel::time` formats dates with English `strftime` directives only.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Support/Number.php
https://github.com/laravel/framework/blob/13.x/src/Illuminate/Support/Carbon.php

### 10. Unique and non-overlapping jobs (`ShouldBeUnique`, `WithoutOverlapping`)

<!-- tier: big · status: open -->

Laravel Rust 0.4 added unique jobs. In 0.5 a dispatch returns `None` when another job holds its lock. Use `tenancy::cache::key` in `unique_id` to keep each tenant's locks separate.

Job middleware to prevent two jobs from running at once is still missing. The scheduler's `without_overlapping` protects scheduled tasks only.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Contracts/Queue/ShouldBeUnique.php
https://github.com/laravel/framework/blob/13.x/src/Illuminate/Contracts/Queue/ShouldBeUniqueUntilProcessing.php
https://github.com/laravel/framework/blob/13.x/src/Illuminate/Queue/Middleware/WithoutOverlapping.php

### 11. Global model scopes (`addGlobalScope`, `withoutGlobalScope`)

<!-- tier: big · status: open -->

A global scope keeps rows like internal staff notes out of every customer-facing query, so one forgotten
`where()` can't leak them. Laravel Rust has scopes you apply per query, with nothing that runs automatically.
Soft deletes in PHP are built on the same hook.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Database/Eloquent/Concerns/HasGlobalScopes.php
https://github.com/laravel/framework/blob/13.x/src/Illuminate/Database/Eloquent/Scope.php

### 12. Named routes (`->name()`, `route('posts.show')`)

<!-- tier: big · status: open -->

Larger apps build links by name all over: controllers, notifications, emails, redirects. Laravel Rust
identifies routes by their handler (`route!(users::show, 1)`), which leaves `inertia`, `view` and `redirect`
routes with nothing to link to, and ties string lookups to Rust module paths instead of stable names.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Routing/Route.php
https://github.com/laravel/framework/blob/13.x/src/Illuminate/Routing/UrlGenerator.php

### 13. Cache tags

<!-- tier: papercut · status: open -->

Tags let you group related cache entries and flush them together when something changes. Laravel Rust's cache
has no tags, so apps maintain versioned key prefixes by hand.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Cache/TaggedCache.php

### 14. SMTP mail transport

<!-- tier: papercut · status: open -->

SMTP is how local dev mailboxes catch mail and how many apps run a backup relay. Laravel Rust bundles Resend,
SES and log transports and leaves SMTP to a custom transport.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Mail/MailManager.php

### 15. Model pruning (`Prunable`, `MassPrunable`, `model:prune`)

<!-- tier: papercut · status: open -->

Tables with a retention window (expired tokens, abandoned signups, old logs, webhook events) define a
`prunable()` query and one scheduled `model:prune` cleans them all. Laravel Rust has neither, so each table
needs its own cleanup command.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Database/Eloquent/Prunable.php
https://github.com/laravel/framework/blob/13.x/src/Illuminate/Database/Eloquent/MassPrunable.php
https://github.com/laravel/framework/blob/13.x/src/Illuminate/Database/Console/PruneCommand.php

### 16. Scheduling in a time zone (`->timezone()`)

<!-- tier: papercut · status: open -->

"Every day at 9 a.m. New York time" has to stay 9 a.m. across daylight saving changes. Laravel Rust evaluates
schedules in UTC only, so you schedule both candidate UTC hours and skip the wrong one in a `when` closure.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Console/Scheduling/ManagesFrequencies.php

### 17. Leaked-password checks (`Password::uncompromised()`)

<!-- tier: papercut · status: open -->

A sensible default password rule rejects passwords found in known data breaches. Laravel Rust's
`PasswordRule` checks length, case, numbers and symbols, with no breach check yet.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Validation/Rules/Password.php

### 18. Custom key for `auth.attempt(..).throttle(..)`

<!-- tier: papercut · status: open -->

Two tenants can each have a user with the same email. Laravel Rust 0.7 throttles `auth.attempt` and `auth.validate` by default under `login:{max}:{millis}:{email}|{network}` (grouping IPv6 addresses by /64), and throttles two-factor codes under `two_factor:{purpose}:{type}:{id}`, both without the tenant. Use a tenant cache store, or on a shared store include the tenant with `tenancy::cache::key` and `laravel::rate_limit` until those throttles accept a custom key.

https://github.com/laravel/framework/blob/13.x/src/Illuminate/Cache/RateLimiter.php

---

### 19. A cache store for queue workers

<!-- tier: blocker · status: planned -->

Laravel Rust 0.7.0 uses the application's default cache for worker signals, error counts, unique locks and debounce markers. A tenant's store needs a tenant. An idle worker has none. A shared default would also share password resets, login throttles and two-factor throttles.

Laravel merged rust-framework#1679 after 0.7.0. Our optional community component provides `app.queue().use_cache("redis")` for Laravel Rust 0.7.0. Run `scripts/test-worker` to reproduce the problem and check the implementation in `compat/`. Check the first release with the selector against the acceptance tests in `proposals/queue-cache.md`.

https://github.com/laravel/rust-framework/issues/1430
https://github.com/laravel/rust-framework/pull/1679

---

## Packages we'll need as crates

These ship as separate Composer packages in PHP, so we expect them as crates outside the core framework.
Listed here in case first-party Rust versions are planned.

- **Wayfinder**, for typed route helpers in the frontend, so a renamed route breaks the build instead of a link.
- **Fortify passkeys**, for Face ID and fingerprint sign-in, which many apps require for admins.
- **Cashier**, for subscriptions: trials, seats, plan changes, failed payments and Stripe webhooks.
- **Horizon**, for a queue dashboard and an alert when jobs wait too long.
- **Reverb**, for a self-hosted production WebSocket server (the Rust `reverb:start` is for local development).
