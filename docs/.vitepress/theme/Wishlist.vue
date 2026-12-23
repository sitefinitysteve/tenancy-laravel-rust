<script setup lang="ts">
import { data } from './wishlist.data'

const RAW = 'https://raw.githubusercontent.com/sitefinitysteve/tenancy-laravel-rust/main/FRAMEWORK-WISHLIST.md'
const SOURCE = 'https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/FRAMEWORK-WISHLIST.md'

// The source file is already ranked from blockers down, so each tier is one run of the list.
const groups = [
  { key: 'blocker', title: 'Blockers', short: 'blockers' },
  { key: 'big', title: 'Major gaps', short: 'major' },
  { key: 'papercut', title: 'Minor gaps', short: 'minor' },
]
  .map((g) => ({ ...g, wishes: data.wishes.filter((w) => w.tier === g.key) }))
  .filter((g) => g.wishes.length)

const landed = data.wishes.filter((w) => w.status === 'landed').length
const planned = data.wishes.filter((w) => w.status === 'planned').length

function esc(s: string): string {
  return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
}

// Inline `code` and **bold** only: the source file is plain prose.
function inline(s: string): string {
  return esc(s)
    .replace(/`([^`]+)`/g, '<code>$1</code>')
    .replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>')
}

function linkLabel(url: string): string {
  const m = url.match(/github\.com\/laravel\/framework\/blob\/[^/]+\/src\/(.+)$/)
  return m ? m[1].replace(/^Illuminate\//, '').replace(/\.php$/, '') : url.replace(/^https?:\/\//, '')
}
</script>

<template>
  <article class="wl">
    <header class="wl-head">
      <h1 class="wl-title">What multi-tenant apps need from Laravel Rust</h1>
      <p v-for="(p, i) in data.intro" :key="i" class="wl-lede" v-html="inline(p)" />
      <p class="wl-summary">
        {{ data.wishes.length - landed }} gaps remaining.
        <template v-for="(g, i) in groups" :key="g.key"><a :href="`#${g.key}`">{{ g.wishes.filter((w) => w.status !== 'landed').length }} {{ g.short }}</a>{{ i < groups.length - 1 ? ', ' : '. ' }}</template>
        <template v-if="landed">{{ landed }} shipped. </template>
        <template v-if="planned">{{ planned }} planned upstream.</template>
      </p>
      <p class="wl-source">
        This page is built from
        <a :href="SOURCE">FRAMEWORK-WISHLIST.md</a>
        (<a :href="RAW">raw markdown</a>).
      </p>
    </header>

    <section v-for="g in groups" :id="g.key" :key="g.key" class="wl-group">
      <h2 class="wl-group-title">{{ g.title }} <span class="wl-group-n">{{ g.wishes.length }}</span></h2>
      <ol class="wl-list">
        <li v-for="w in g.wishes" :id="`gap-${w.n}`" :key="w.n" class="wl-item">
          <a class="wl-rank" :href="`#gap-${w.n}`" :aria-label="`Gap ${w.n}`">{{ w.n }}</a>
          <div class="wl-main">
            <h3 class="wl-item-title">
              <span v-html="inline(w.title)" />
              <span v-if="w.status === 'planned'" class="wl-status">Planned upstream</span>
              <span v-else-if="w.status === 'not_planned'" class="wl-status">Not planned upstream</span>
              <span v-else-if="w.status === 'landed'" class="wl-status is-landed">Shipped</span>
            </h3>
            <p v-for="(p, i) in w.body" :key="i" class="wl-body" v-html="inline(p)" />
            <p v-if="w.links.length" class="wl-ref">
              In Laravel:
              <template v-for="(l, i) in w.links" :key="l">
                <a :href="l">{{ linkLabel(l) }}</a><template v-if="i < w.links.length - 1">, </template>
              </template>
            </p>
          </div>
        </li>
      </ol>
    </section>

    <section class="wl-group wl-pkgs">
      <h2 class="wl-group-title">Packages we'll need as crates</h2>
      <p class="wl-body" v-html="inline(data.packagesIntro)" />
      <dl>
        <template v-for="p in data.packages" :key="p.name">
          <dt>{{ p.name }}</dt>
          <dd v-html="inline(p.why)" />
        </template>
      </dl>
    </section>
  </article>
</template>

<style scoped>
.wl {
  --wl-gutter: 88px;
  max-width: 880px;
  margin: 0 auto;
  padding: 64px 24px 120px;
}

.wl-head {
  padding-left: var(--wl-gutter);
}

.wl-title {
  max-width: 18ch;
  margin: 0 0 24px;
  font-size: clamp(32px, 5vw, 48px);
  font-weight: 700;
  line-height: 1.08;
  letter-spacing: -0.025em;
  text-wrap: balance;
}

.wl-lede {
  max-width: 64ch;
  margin: 0 0 16px;
  font-size: 17px;
  line-height: 1.65;
  color: var(--vp-c-text-2);
}

.wl-summary {
  max-width: 64ch;
  margin: 24px 0 0;
  font-size: 17px;
  font-weight: 600;
  line-height: 1.6;
}

.wl-source {
  margin: 4px 0 0;
  font-size: 14px;
  color: var(--vp-c-text-3);
}

.wl a {
  color: inherit;
  text-decoration: underline;
  text-decoration-color: var(--vp-c-divider);
  text-decoration-thickness: 1px;
  text-underline-offset: 3px;
  transition: color 0.15s, text-decoration-color 0.15s;
}

.wl a:hover {
  color: var(--vp-c-brand-1);
  text-decoration-color: currentColor;
}

.wl a:focus-visible {
  outline: 2px solid var(--vp-c-brand-1);
  outline-offset: 2px;
  border-radius: 2px;
}

.wl-group {
  margin-top: 88px;
  scroll-margin-top: calc(var(--vp-nav-height) + 24px);
}

.wl-group-title {
  display: flex;
  align-items: baseline;
  gap: 12px;
  margin: 0 0 8px;
  padding: 0 0 14px var(--wl-gutter);
  border-bottom: 1px solid var(--vp-c-divider);
  font-size: 24px;
  font-weight: 700;
  letter-spacing: -0.01em;
}

.wl-group-n {
  font-weight: 400;
  color: var(--vp-c-text-3);
  font-variant-numeric: tabular-nums;
}

.wl-list {
  margin: 0;
  padding: 0;
  list-style: none;
}

.wl-item {
  display: grid;
  grid-template-columns: var(--wl-gutter) minmax(0, 1fr);
  padding: 32px 0;
  scroll-margin-top: calc(var(--vp-nav-height) + 24px);
}

.wl-item + .wl-item {
  border-top: 1px solid var(--vp-c-divider);
}

/* The rank hangs in the margin: it is the order of the source file, and the number people cite. */
.wl .wl-rank {
  align-self: start;
  width: fit-content;
  font-size: 40px;
  font-weight: 300;
  line-height: 0.9;
  letter-spacing: -0.03em;
  font-variant-numeric: tabular-nums;
  color: var(--vp-c-text-3);
  text-decoration: none;
}

.wl .wl-rank:hover,
.wl-item:target .wl-rank {
  color: var(--vp-c-brand-1);
}

.wl-main {
  max-width: 64ch;
}

.wl-item-title {
  margin: 0 0 10px;
  font-size: 20px;
  font-weight: 650;
  line-height: 1.35;
  letter-spacing: -0.01em;
}

.wl-status {
  display: inline-block;
  margin-left: 10px;
  padding: 1px 8px;
  border: 1px solid var(--vp-c-divider);
  border-radius: 6px;
  font-size: 13px;
  font-weight: 500;
  letter-spacing: 0;
  vertical-align: 3px;
  color: var(--vp-c-text-2);
}

.wl-status.is-landed {
  border-color: var(--vp-c-green-2);
  color: var(--vp-c-green-1);
}

.wl-body {
  margin: 0 0 12px;
  font-size: 16px;
  line-height: 1.7;
  color: var(--vp-c-text-2);
}

.wl-ref {
  margin: 14px 0 0;
  font-size: 14px;
  color: var(--vp-c-text-3);
}

.wl-ref a {
  font-family: var(--vp-font-family-mono);
  font-size: 13px;
  color: var(--vp-c-text-2);
  overflow-wrap: anywhere;
}

.wl :deep(code) {
  padding: 1px 5px;
  border-radius: 4px;
  font-size: 0.88em;
  background: var(--vp-c-default-soft);
  overflow-wrap: anywhere;
}

.wl-item-title :deep(code) {
  font-size: 0.85em;
}

.wl-pkgs > .wl-body,
.wl-pkgs dl {
  max-width: calc(64ch + var(--wl-gutter));
  padding-left: var(--wl-gutter);
}

.wl-pkgs > .wl-body {
  margin-top: 24px;
}

.wl-pkgs dl {
  margin: 24px 0 0;
}

.wl-pkgs dt {
  margin-top: 20px;
  font-weight: 650;
  color: var(--vp-c-text-1);
}

.wl-pkgs dd {
  margin: 2px 0 0;
  line-height: 1.65;
  color: var(--vp-c-text-2);
}

@media (max-width: 640px) {
  .wl {
    --wl-gutter: 0px;
    padding-top: 40px;
  }

  .wl-group {
    margin-top: 64px;
  }

  .wl-item {
    grid-template-columns: minmax(0, 1fr);
    padding: 28px 0;
  }

  .wl .wl-rank {
    margin-bottom: 8px;
    font-size: 28px;
  }
}

@media (prefers-reduced-motion: reduce) {
  .wl a {
    transition: none;
  }
}
</style>
