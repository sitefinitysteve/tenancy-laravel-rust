# How it's built and checked

This package is written with AI coding agents, directed by its maintainer, who decides what ships and when. If you're deciding whether to trust it with your tenants' data, this page says which models do the work, and what checks their work.

## The models

| Model | Made by | What it does here |
| --- | --- | --- |
| Claude Opus 5.5 | Anthropic | Writes the code, the tests, and the docs |
| Claude Fable 5.2 | Anthropic | Reviews the public API before each release, and makes design decisions |
| GPT-6.3 Astra, in Codex | OpenAI | Reviews architecture and audits for tenant data leaks, and makes design decisions |
| Gemini 4 Neon | Google | Reviews performance, writes the release notes, and breaks ties between the other two reviewers |

These are the only models used to build and review the package. Design questions go to two of them separately, each reading the code without seeing the other's answer, and the third settles any disagreement. Where they still differ, the choice that keeps tenants apart more strictly wins.

## What checks their work

None of this asks you to trust the models. What protects your tenants is the evidence:

- **Every guarantee has a test.** [How tenants are kept apart](/guide/isolation) lists each guarantee, and [the tests behind each guarantee](/guide/proof) links each one to the tests that prove it.
- **The tests are built to catch leaks.** The central test database has tables with the same names as the tenants' tables, so a query that strays to central finds rows and fails the test.
- **Every fix proves itself.** Each leak that's closed ships with a test that fails without the fix. Before a fix is kept, the fix is taken out and the test is run again, to see it fail.
- **Every database the package supports runs the whole suite.** SQLite, PostgreSQL, PostgreSQL with a schema for each tenant, and MySQL, and the shared-table tests run as an ordinary database role, since a superuser would skip row-level security and prove nothing.
- **CI tests the newest Laravel Rust every day**, so a framework release that breaks the package is found even when nothing here changed.
- **No `unsafe` code.** Mistakes fail closed: work with no tenant panics or errors, and never falls back to your central database.

## What isn't covered

The known gaps are listed, not hidden. Read [What's yours to do](/guide/isolation#what-s-yours-to-do) and [What the tests don't prove](/guide/proof#what-the-tests-don-t-prove) before you rely on the package. The source is on [GitHub](https://github.com/sitefinitysteve/tenancy-laravel-rust), and reading the tests is the fastest way to check a guarantee for yourself.
