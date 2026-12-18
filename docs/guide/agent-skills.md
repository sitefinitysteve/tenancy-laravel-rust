# Agent skills

You can teach your coding agent to add, upgrade or check tenancy in your Laravel Rust application. Each skill is one file. Paste the prompt for the one you want into your agent at the root of your application.

## Add tenancy

The agent asks how you want to [keep tenants apart](/guide/isolation-modes), [identify them](/guide/identification) and divide your tables. It records your choices in `TENANCY.md`, sets up the package with [strict mode](/guide/central#strict-mode) and writes [tests with two tenants](/guide/testing).

```text
Download https://raw.githubusercontent.com/sitefinitysteve/tenancy-laravel-rust/main/skills/adding-tenancy/SKILL.md into .agents/skills/adding-tenancy/SKILL.md, list `adding-tenancy` under Skills in AGENTS.md if missing, and follow it to add tenancy to my project.
```

## Upgrade tenancy

The agent checks your installed version, updates the dependency and applies the [upgrade guide](/guide/upgrade) in order. It reports what you need to do before and after deployment. You can ask for a specific release.

```text
Download https://raw.githubusercontent.com/sitefinitysteve/tenancy-laravel-rust/main/skills/upgrading-tenancy/SKILL.md into .agents/skills/upgrading-tenancy/SKILL.md, list `upgrading-tenancy` under Skills in AGENTS.md if missing, and follow it to upgrade tenancy to the latest release.
```

## Audit your setup

The agent reviews your code against [the isolation guarantees and your responsibilities](/guide/isolation). It runs [`tenants:check`](/guide/commands#tenants-check) and your tests in an isolated copy when available. It reports each finding with its location and a suggested fix. The review leaves your application alone.

```text
Download https://raw.githubusercontent.com/sitefinitysteve/tenancy-laravel-rust/main/skills/auditing-tenancy/SKILL.md into .agents/skills/auditing-tenancy/SKILL.md, list `auditing-tenancy` under Skills in AGENTS.md if missing, and follow it to audit my tenancy setup.
```

## Using a skill again

Keep the skill and its `AGENTS.md` entry in your application. Next time, just ask “Add tenancy to my project”, “Upgrade tenancy” or “Audit my tenancy setup”.

Starting with 0.19, the crate includes the guides under `docs/guide/` and the skills under `skills/`. Your agent uses `cargo metadata` to find the guides that match your lockfile. You can also copy the skill from the installed crate into `.agents/skills/` if you want the version that shipped with that release.
