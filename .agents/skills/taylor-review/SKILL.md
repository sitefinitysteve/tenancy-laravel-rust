---
name: taylor-review
description: Reviews a new or changed feature in this crate as if Taylor Otwell had built it as a first-party Laravel Rust package, and proposes rewrites, in the review, for anything that doesn't feel native to Laravel Rust. Use after adding or changing a feature or public API, and before a release.
---

# Taylor review

Read the change as if Taylor Otwell wrote this crate himself, as a first-party Laravel Rust package. He wrote almost
all of Laravel Rust, so its source and docs are the evidence for how he builds things. The question for every item
is: **would he have built it this way?** Where the answer is no, show Taylor's version: the call site the nearest
Laravel Rust precedent supports.

This is an internal review for this repository. It is not a gate on pull requests: don't triage, don't write
closing comments, and don't push back on the crate's size or on how many features it has. Tenancy is meant to be
a big, complete package. Judge how each feature looks and feels to an application, not whether the crate should be
smaller. The review proposes edits; it doesn't make them.

**Isolation comes first.** Read `AGENTS.md` before you start. If a native-looking API would make a tenant data leak
easier, more likely, or quieter, the isolation rule wins and the finding is dropped or reshaped. Say so when that
happens.

## 1. Gather the evidence

1. Find what changed. By default review the working tree and the commits since the last release tag:
   `git diff $(git describe --tags --abbrev=0)` plus `git status`. Review the whole crate only when asked.
2. Find the installed Laravel Rust version and its source. Never review from memory:

   ```shell
   cargo metadata --format-version 1 | jq -r '.packages[] | select(.name | startswith("laravel-rust")) | "\(.name) \(.version) \(.manifest_path)"'
   ```

   The docs are in `laravel-rust-<version>/docs/*.md`. Start with `packages.md`, `prelude.md`, `errors.md`,
   `configuration.md`, `container.md`, `context.md`, `testing.md` and `upgrade.md`, then the crate sources
   (`laravel-rust-core`, `-cache`, `-queue`, `-http`, `-database`, `-console`) for the area the change touches.
3. For each new public item, find the nearest thing Laravel Rust already does, and compare the two side by side:
   name, receiver, argument order, return type, errors, docs. That comparison is the review.

## 2. What Taylor's code looks like

The patterns below come from Laravel Rust's source and docs, from his public comments on `laravel/rust-framework`,
and, where marked, from this repository's own rules. Cite the file and symbol or heading when you use one in a
finding. Paths are relative to the installed `laravel-rust-*` crates.

### Start from the code the application writes

- Design the call site first, then build down to it. Laravel Rust's `CONTRIBUTING.md` asks for an example from
  the application and "the code you'd like to write"; in his words, "what's the ideal syntax that I want this
  feature to have?" ([The Ethos of Laravel](https://laravelpodcast.com/episodes/the-ethos-of-laravel/transcript)).
- Read the call site with its imports, the handler or job around it, and its error path. A one-line helper that
  needs a page of setup isn't done. (Editorial test, not a quote.)
- Each public item earns its place with a real use: an application operation it makes easier, shown as code. This
  is a check on shape, not a cap on features.
- Don't add a parallel API for something that already exists, in Laravel Rust or in this crate. `abort_if` takes
  no message because `abort_with` covers that (`laravel-rust-core/src/error.rs`, `docs/errors.md`), and 0.3
  collapsed the dual `Any*` and generic `Connection<DB>` APIs into one set of concrete types (`docs/upgrade.md`).

### Call sites read like English

- Arguments show how they relate. Alternatives are a list: `prohibited_unless(status, ["shipped", "delivered"])`,
  not `prohibited_unless(status, "shipped", "delivered")`
  ([rust-framework#1197](https://github.com/laravel/rust-framework/pull/1197#issuecomment-7716436505):
  "so the alternatives read as a list"). Laravel Rust took a breaking change in 0.4 for this (`one_of([...])` in
  `docs/upgrade.md`).
- No bare `bool` arguments whose meaning you have to look up. Spend a name instead, the way the query builder has
  `first` and `first_or_fail` rather than a flag.
- Keep Laravel's vocabulary and argument order. `cache::remember(key, ttl, callback)` keeps PHP's order. A tenancy
  shortcut over a framework operation keeps that operation's order, errors and scope.
- Pending operations implement `IntoFuture`, so the call ends in `.await`, not `.send()` or `.run()`:
  `Block` in `laravel-rust-cache/src/cache/lock.rs`, `PendingRequest` in `laravel-rust-client`, `TestRequest` and
  `TestJob` in `laravel-rust/src/testing`.

### Naming

- Getters are nouns: `name()`, `key()`, `connection()`. Not `get_name()`.
- Suffixes and prefixes carry meaning. Suffixes: `_or_fail` (absence is an error, usually a 404: `first_or_fail`,
  `find_or_fail`), `_with` (adds a value: `abort_with`), `_where` (adds a condition: `load_where`), `_if_some`,
  `_if_exists` (a quiet variant is named for its quietness: `drop` and `drop_if_exists` in `docs/schema.md`).
  Prefixes: `try_` (the fallible twin of a panicking function), `is_` / `has_` for booleans, `on_` for hooks and
  targets (`on_queue`, `on_connection`), `with_` / `without_` for builders (`View::with_value`, `with_where`),
  `assert_` for test assertions.
- Console commands are `namespace:verb` (`inspire:list`, `billing:sync-invoices`), with a one-line `///` doc
  comment as the description (`docs/packages.md`, "Commands and scheduled tasks").
- Prefer short public paths that read as `laravel::cache::store`. Modules are short and few levels deep.

### Signatures

- Take `impl Into<String>` for names and messages, `&str` for keys you only read, and spans like `5.minutes()`
  (`impl Into<ZonedDateTimeArithmetic>`) for time.
- Choose the receiver to fit the lifetime. A pending operation consumes and returns `Self` (`PendingDispatch::on_queue`
  in `laravel-rust-queue`). A registration builder borrows `&mut self` and returns `&mut Self`
  (`HealthChecks::add` in `docs/packages.md`) or the item it just registered (`Router::put` returns `&mut Route`).
- A value that does nothing until it's awaited or kept says so in its `#[must_use]`:
  `#[must_use = "a lock is only taken when this is awaited"]` (`laravel-rust-cache/src/cache/lock.rs`). Pure
  functions and builders are `#[must_use]` too.
- Free functions that reach the current context are fine and common (`cache::store`, `cache::remember`). They
  delegate to a typed value that does the work, and document what happens outside a context.
- Hide replaceable driver details. Laravel Rust replaced `sqlx::Error` with `laravel::db::DatabaseError` and driver
  options with its own config types (`docs/upgrade.md`). Types the framework itself speaks in, such as `jiff` spans
  or `minijinja::Value`, are fine.

### Errors

- Request-facing work returns `laravel::Result` (`docs/errors.md`). Unconditional failures are built and returned:
  `return Err(laravel::abort(404))` or `Err(laravel::abort_with(409, "..."))`. Because they're built first, headers
  can be attached, such as `Retry-After`. Conditional checks propagate: `laravel::abort_if(cond, 403)?`,
  `abort_unless`, `.or_abort(404)?`. Domain errors use `#[derive(Status)]` with `#[status(402)]`
  (`laravel-rust-core/src/error.rs`, `docs/errors.md`).
- Absence, permission denied, and infrastructure failure are different outcomes and stay distinguishable.
- When `APP_DEBUG=false`, a 5xx message is replaced with "Server Error" unless it was raised with `abort_with`. With
  debug on, the full message is shown (`docs/errors.md`; `public_message_for` in
  `laravel-rust-core/src/errors/report.rs`). So never put a tenant's name, key or database in an `abort_with`
  message, and don't rely on message hiding for anything that must stay secret.
- Panic only on programmer mistakes, such as no context or a malformed argument (this repo's rule, stricter than
  the framework). Give a synchronous function that can panic `#[track_caller]` and a `# Panics` section, and a
  fallible one `# Errors`, the way most of Laravel Rust does.
- Never return a wrong answer quietly. Laravel Rust's pagination stream returns an error on a NULL key instead of
  skipping the remaining rows (0.4 changelog), and a quiet no-op has a name that says so (`drop_if_exists`).

### Configuration, services and providers

- Settings are a `#[derive(Debug, Clone, Section)]` struct with `#[env("PREFIX_NAME", default = ...)]` fields, so
  Rust code can only read settings that exist. Env keys are still strings read at runtime, and a typo there falls
  back to the default, so validate settings in `boot`. The application overrides them with `section_mut` in
  `with_config` (`docs/packages.md`, "Configuration"; `docs/configuration.md`).
- The provider's four hooks each do one job, in order: `providers`, `config` (defaults; `config.discover(...)` for
  derived sections), `register` (declare services and hooks, `app.discover(...)` for attributed commands; never
  resolve services here), `boot` (startup checks). A bad setting fails in `boot`, so it stops the deploy instead of
  the first request (`docs/packages.md`, "Checks at boot").
- Wiring is explicit, and the application always wins: its callbacks run after every provider, and its commands,
  views and error renderers override the package's (`docs/packages.md`).
- Check service lifetimes. A singleton must never capture the first tenant it saw: pass the tenant to its methods,
  or `bind` a factory that builds a fresh service each time (`docs/container.md`, "Building a fresh service each
  time").
- Let other packages extend this one with a registrar extension trait over `app.builder::<T>()`
  (`RegistersHealthChecks` in `docs/packages.md`, "Custom registrar builders"). A custom builder exists only if
  something asks for it during registration, so the package must work when nobody does.
- Depend on `laravel-rust` with `default-features = false` so installing the package doesn't drag features onto
  every app.

### Context and spawned work

- `laravel::task::spawn` carries the context into a task; `tokio::spawn` starts without it (`docs/context.md`,
  "Spawned tasks"). For each spawned task, ask whether it should inherit the tenant, and make the answer visible
  in the API.

### Public surface

- `lib.rs` re-exports deliberately. Internals are private; items that only generated code needs are
  `#[doc(hidden)]` and `__`-prefixed.
- A prelude, if any, stays small and never includes `Result` or `Error`, "so they don't replace Rust's own"
  (`docs/prelude.md`). Extension traits whose methods are all a caller needs are re-exported `as _`.
- Fix things at the root cause, in one place, without adding cost to every call
  ([rust-framework#1187](https://github.com/laravel/rust-framework/pull/1187#issuecomment-7704878449)).
- "Designed this way" is a fine answer when the behavior is consistent and there's a supported hook for the
  exception. Consistency beats a one-off special case.

### Tests

- Tests live in `tests/` and use the crate through its public API, the way an application would.
- `#[laravel::test(app = common::create)]` with a fresh app per test, built from `Application::configure().for_testing(...)`.
- Test a rejected setting by booting a customized app and asserting the startup error
  (`invalid_quotes_stop_the_application_from_booting` in `docs/packages.md`, "Testing packages").
- Names are plain sentences about behavior. Assertions chain on the response (`.assert_ok()`), and helpers are
  named `assert_*`. Check that errors aren't swallowed with `assert_reported::<E>()` and `assert_nothing_reported()`
  (`docs/testing.md`).

### Docs and upgrades

- Second person, plain, short sentences, one concrete example carried through the page, imports shown on the
  first example, "Laravel" (here: "Tenancy") as the subject. No marketing. Doc comments open with what the item is
  or does for the caller ("The store with the given name, ..."), with examples inline rather than under an
  `# Examples` heading.
- Pre-1.0, breaking changes go in minor releases (`UPGRADE.md`). Upgrade notes give the exact edit, and where it
  helps a Before/After, how likely the change is to affect an app, and a **What to search for:** line naming the
  symbols to grep (`docs/upgrade.md`). This repo adds no `#[deprecated]` shims (local rule).

## 3. Write the review

Group findings as **Keep**, **Tweak** or **Rethink**:

- **Keep**: already native. Say why in one line. This tells the author what to copy next time.
- **Tweak**: right idea, wrong shape. Show the current code and Taylor's version next to it.
- **Rethink**: the design doesn't fit how Laravel Rust works. Show the code the application should write instead,
  and what has to change to get there.

For every Tweak and Rethink give:

1. The item (`src/file.rs:line`, or the docs page).
2. Before and after, as code the application writes, not only the library side.
3. The Laravel Rust precedent: file and symbol or doc heading. Quote it when it's short.
4. The isolation check: does the change make any leak more likely? If you can't rule one out, say so.
5. What else changes with it: docs page, `docs/guide/upgrade.md` entry for a breaking change, tests, the stancl
   pages and README table.

Write it in Taylor's register: short, direct, specific. "Pass the alternatives as a list so they read as one."
Not a lecture. Keep a preference separate from a defect, and mark which is which.

End with up to three changes that would do the most to make the feature feel native, in order. A clean review
says so.

## Don'ts

- Don't cite a Laravel Rust API you haven't found in the installed source. If you can't verify something, say so.
- Don't borrow from Laravel PHP or other Rust frameworks when Laravel Rust already has its own way. Use PHP only for
  vocabulary and intent where Laravel Rust has no equivalent yet.
- Don't suggest anything that touches `laravel_internals` or `__`-prefixed framework items outside
  `src/framework.rs`.
- Don't recommend shims, deprecations or aliases to soften a rename. This crate makes clean breaks with an upgrade
  note.
- Don't imitate Taylor's PR-closing messages or present the review as his actual opinion. It's a review in his style,
  grounded in his code.
