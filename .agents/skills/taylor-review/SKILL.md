---
name: taylor-review
description: Reviews a new or changed feature in this crate as if Taylor Otwell had built it as a first-party Laravel Rust package, and rewrites anything that doesn't feel native to Laravel Rust. Use after adding or changing a feature or public API, and before a release.
---

# Taylor review

Read the change as if Taylor Otwell wrote this crate himself, as a first-party Laravel Rust package. He wrote almost
all of Laravel Rust, so its source and docs are the evidence for how he builds things. The question for every item
is: **would he have built it this way?** Where the answer is no, show the code he would have written.

This is an internal review for this repository. It is not a gate on pull requests: don't triage, don't write
closing comments, and don't push back on the crate's size or on how many features it has. Tenancy is meant to be
a big, complete package (Taylor's own answer to "should this be in the framework?" is "release it as a package").
Judge how each feature looks and feels to an application, not whether the crate should be smaller.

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
   `configuration.md`, `testing.md`, `context.md` and `upgrade.md`, then the crate sources (`laravel-rust-cache`,
   `-queue`, `-http`, `-database`, `-console`) for the area the change touches.
3. For each new public item, find the nearest thing Laravel Rust already does, and compare the two side by side:
   name, receiver, argument order, return type, errors, docs. That comparison is the review.

## 2. What Taylor's code looks like

Every pattern below comes from Laravel Rust's own source and docs. Cite the file and symbol or heading when you use
one in a finding.

### Start from the code the application writes

- Design the call site first, then build down to it. Laravel Rust's `CONTRIBUTING.md` asks for "the code you'd like
  to write", and in his words: "what's the ideal syntax that I want this feature to have?"
  ([The Ethos of Laravel](https://laravelpodcast.com/episodes/the-ethos-of-laravel/transcript)).
- Read the call site aloud with its imports, the handler or job around it, and its error path. If the one-line
  helper needs a page of setup, it isn't done.
- Each public item earns its place with a real use: an application operation it makes easier, shown as code. This
  is a check on shape, not a cap on features.
- Don't add a parallel API for something that already exists, in Laravel Rust or in this crate. Laravel Rust has
  `abort_with` instead of messages on `abort_if`, and collapsed its dual `Any*` and generic `Connection<DB>` APIs
  into one set of concrete types (`docs/upgrade.md`).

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

### Naming

- Getters are nouns: `name()`, `key()`, `connection()`. Not `get_name()`.
- Suffixes carry meaning: `_or_fail` (absence is an error, usually a 404: `first_or_fail`, `find_or_fail`),
  `_with` (adds a value: `abort_with`, `View::with_value`), `_where` (adds a condition: `with_where`, `load_where`),
  `_if_some`, `try_` (the fallible twin of a panicking function), `is_` / `has_` for booleans, `on_` for hooks and
  targets (`on_queue`, `on_connection`), `with_` / `without_` for builders, `assert_` for test assertions.
- Console commands are `namespace:verb` (`inspire:list`, `billing:sync-invoices`), with a one-line `///` doc
  comment as the description (`docs/packages.md`, "Commands and scheduled tasks").
- Modules are short, singular and flat (`cache`, `queue`, `db`, `str`), and paths read as `laravel::cache::store`.

### Signatures

- Take `impl Into<String>` for names and messages, `&str` for keys you only read, and spans like `5.minutes()`
  (`impl Into<ZonedDateTimeArithmetic>`) for time.
- Choose the receiver to fit the lifetime. A pending operation consumes and returns `Self` (`PendingDispatch::on_queue`
  in `laravel-rust-queue`). A registration builder takes and returns `&mut Self` (`Router::put` returns `&mut Route`,
  `HealthChecks::add` in `docs/packages.md`).
- A value that does nothing until it's awaited or kept says so in its `#[must_use]`:
  `#[must_use = "a lock is only taken when this is awaited"]` (`laravel-rust-cache`, `cache/lock.rs`). Pure
  functions and builders are `#[must_use]` too.
- Free functions that reach the current context are fine and common (`cache::store`, `cache::remember`). They
  delegate to a typed value that does the work, and document what happens outside a context.
- Keep third-party types out of public signatures. Laravel Rust replaced `sqlx::Error` with
  `laravel::db::DatabaseError` and driver options with its own config types (`docs/upgrade.md`).

### Errors

- Request-facing work returns `laravel::Result` and fails with `laravel::abort(status)`, `abort_with`,
  `abort_if` / `abort_unless`, `.or_abort(404)?`, or a `#[derive(Status)]` error type (`docs/errors.md`). The
  `abort*` functions return an `Error`; the caller writes `?`.
- Absence, permission denied, and infrastructure failure are different outcomes and stay distinguishable.
- Panic only on programmer mistakes, such as no context or a malformed argument. Every function that can panic
  has `#[track_caller]` and a `# Panics` section, and every fallible one has `# Errors`. Laravel Rust uses these
  hundreds of times.
- Never fail quietly. Laravel Rust returns an error rather than silently skipping rows, and calls out ids that no
  job carries and precision lost "with no error". A wrong answer is worse than an error.

### Configuration and providers

- Settings are a `#[derive(Debug, Clone, Section)]` struct with `#[env("PREFIX_NAME", default = ...)]` fields, so
  a misspelled setting is a compile error. The application overrides them with `section_mut` in `with_config`
  (`docs/packages.md`, "Configuration"; `docs/configuration.md`).
- The provider's four hooks each do one job, in order: `providers`, `config` (defaults), `register` (declare
  services and hooks; never resolve services here), `boot` (startup checks). A bad setting fails in `boot`, so it
  stops the deploy instead of the first request (`docs/packages.md`, "Checks at boot").
- Wiring is explicit, and the application always wins: its callbacks run after every provider, its commands,
  views and error renderers override the package's.
- Let other packages extend this one with a registrar extension trait over `app.builder::<T>()`
  (`RegistersHealthChecks` in `docs/packages.md`, "Custom registrar builders").
- Depend on `laravel-rust` with `default-features = false` so installing the package doesn't drag features onto
  every app.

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
- Names are plain sentences about behavior: `invalid_quotes_stop_the_application_from_booting`.
- Assertions read as chains on the response (`.assert_ok()`), and helpers are named `assert_*`.

### Docs and upgrades

- Second person, plain, short sentences, one concrete example carried through the page, imports shown on the
  first example, "Laravel" (here: "Tenancy") as the subject. No marketing. Doc comments open with what the item is
  or does for the caller ("The store with the given name, ..."), with examples inline rather than under an
  `# Examples` heading.
- Pre-1.0, breaking changes go in minor releases, never `#[deprecated]` shims. Each one gets a Before/After, how
  likely it is to affect an app, and a **What to search for:** line naming the exact symbols to grep
  (`docs/upgrade.md`, `UPGRADE.md`).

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

End with the three changes that would do the most to make the feature feel native, in order.

## Don'ts

- Don't cite a Laravel Rust API you haven't found in the installed source. If you can't verify something, say so.
- Don't borrow from Laravel PHP or other Rust frameworks when Laravel Rust already has its own way. Use PHP only for
  vocabulary and intent where Laravel Rust has no equivalent yet.
- Don't suggest anything that touches `laravel_internals` or `__`-prefixed framework items outside
  `src/framework.rs`.
- Don't recommend shims, deprecations or aliases to soften a rename. This crate makes clean breaks with an upgrade
  note, as Laravel Rust does.
- Don't imitate Taylor's PR-closing messages or present the review as his actual opinion. It's a review in his style,
  grounded in his code.
