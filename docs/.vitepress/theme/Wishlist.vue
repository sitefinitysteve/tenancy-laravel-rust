<script setup lang="ts">
import { computed, ref } from 'vue'
import { data } from './wishlist.data'

const RAW = 'https://raw.githubusercontent.com/sitefinitysteve/tenancy-laravel-rust/main/FRAMEWORK-WISHLIST.md'
const SOURCE = 'https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/FRAMEWORK-WISHLIST.md'

const tiers = [
  { key: 'all', label: 'All' },
  { key: 'blocker', label: 'Blocker' },
  { key: 'big', label: 'Major' },
  { key: 'papercut', label: 'Minor' },
] as const

const filter = ref<(typeof tiers)[number]['key']>('all')
const shown = computed(() => data.wishes.filter((w) => filter.value === 'all' || w.tier === filter.value))
const count = (t: string) => data.wishes.filter((w) => w.tier === t).length
const planned = computed(() => data.wishes.filter((w) => w.status !== 'open').length)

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
  <div class="wl">
    <header class="wl-hero">
      <p class="wl-eyebrow">Laravel Rust · framework parity</p>
      <h1 class="wl-title">What multi-tenant apps need from Laravel Rust</h1>
      <p v-for="(p, i) in data.intro" :key="i" class="wl-lede" v-html="inline(p)" />

      <dl class="wl-stats">
        <div><dt>{{ data.wishes.length }}</dt><dd>framework gaps</dd></div>
        <div class="is-blocker"><dt>{{ count('blocker') }}</dt><dd>blockers</dd></div>
        <div class="is-planned"><dt>{{ planned }}</dt><dd>planned upstream</dd></div>
        <div class="is-landed"><dt>✓</dt><dd>Precognition shipped in #1127</dd></div>
      </dl>

      <div class="wl-actions">
        <a class="wl-btn wl-btn-brand" :href="RAW">Raw markdown</a>
        <a class="wl-btn" :href="SOURCE">View on GitHub</a>
      </div>
    </header>

    <nav class="wl-filters" aria-label="Filter framework gaps">
      <button
        v-for="t in tiers"
        :key="t.key"
        type="button"
        class="wl-chip"
        :class="[`tier-${t.key}`, { active: filter === t.key }]"
        :aria-pressed="filter === t.key"
        @click="filter = t.key"
      >
        {{ t.label }}
        <span class="wl-chip-n">{{ t.key === 'all' ? data.wishes.length : count(t.key) }}</span>
      </button>
    </nav>

    <ol class="wl-grid">
      <li v-for="w in shown" :key="w.n" class="wl-card" :class="`tier-${w.tier}`">
        <div class="wl-card-top">
          <span class="wl-num">{{ String(w.n).padStart(2, '0') }}</span>
          <span class="wl-tier">{{ w.tier === 'blocker' ? 'Blocker' : w.tier === 'big' ? 'Major' : 'Minor' }}</span>
          <span v-if="w.status === 'planned'" class="wl-status">Planned</span>
          <span v-else-if="w.status === 'landed'" class="wl-status is-landed">Shipped</span>
        </div>
        <h2 class="wl-card-title" v-html="inline(w.title)" />
        <p v-for="(p, i) in w.body" :key="i" class="wl-card-body" v-html="inline(p)" />
        <div v-if="w.links.length" class="wl-links">
          <span class="wl-links-label">In Laravel PHP</span>
          <a v-for="l in w.links" :key="l" :href="l" class="wl-link">{{ linkLabel(l) }}</a>
        </div>
      </li>
    </ol>

    <section class="wl-pkgs">
      <h2>Ecosystem packages</h2>
      <p class="wl-pkgs-intro" v-html="inline(data.packagesIntro)" />
      <ul>
        <li v-for="p in data.packages" :key="p.name">
          <strong>{{ p.name }}</strong>
          <span v-html="inline(p.why)" />
        </li>
      </ul>
    </section>
  </div>
</template>

<style scoped>
.wl {
  --wl-blocker: #f53003;
  --wl-big: #f59e0b;
  --wl-papercut: #10b981;
  max-width: 1152px;
  margin: 0 auto;
  padding: 48px 24px 96px;
}

.wl-hero {
  position: relative;
  padding: 40px;
  border-radius: 24px;
  background:
    radial-gradient(120% 140% at 100% 0%, var(--vp-c-brand-soft), transparent 60%),
    var(--vp-c-bg-soft);
  overflow: hidden;
}

.wl-eyebrow {
  margin: 0 0 8px;
  font-size: 13px;
  font-weight: 600;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--vp-c-brand-1);
}

.wl-title {
  max-width: 780px;
  margin: 0 0 16px;
  font-size: clamp(28px, 4.2vw, 44px);
  font-weight: 800;
  line-height: 1.12;
  letter-spacing: -0.02em;
}

.wl-lede {
  max-width: 760px;
  margin: 0 0 12px;
  font-size: 17px;
  line-height: 1.65;
  color: var(--vp-c-text-2);
}

.wl-stats {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 12px;
  margin: 28px 0 0;
}

.wl-stats div {
  padding: 16px 18px;
  border-radius: 16px;
  background: var(--vp-c-bg);
}

.wl-stats dt {
  font-size: 34px;
  font-weight: 800;
  line-height: 1;
  font-variant-numeric: tabular-nums;
}

.wl-stats dd {
  margin: 6px 0 0;
  font-size: 13px;
  color: var(--vp-c-text-2);
}

.wl-stats .is-blocker dt {
  color: var(--wl-blocker);
}

.wl-stats .is-planned dt {
  color: var(--wl-big);
}

.wl-stats .is-landed dt {
  color: var(--wl-papercut);
}

.wl-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 12px;
  margin-top: 24px;
}

.wl-btn {
  padding: 10px 20px;
  border-radius: 999px;
  border: 1px solid var(--vp-c-divider);
  font-weight: 600;
  font-size: 14px;
  text-decoration: none;
  color: var(--vp-c-text-1);
  background: var(--vp-c-bg);
  transition: transform 0.15s ease, border-color 0.15s ease;
}

.wl-btn:hover {
  transform: translateY(-1px);
  border-color: var(--vp-c-brand-1);
}

.wl-btn-brand {
  border-color: transparent;
  background: var(--vp-c-brand-1);
  color: #fff;
}

.wl-filters {
  position: sticky;
  top: var(--vp-nav-height);
  z-index: 5;
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin: 32px 0 20px;
  padding: 12px 0;
  background: var(--vp-c-bg);
}

.wl-chip {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 8px 14px;
  border-radius: 999px;
  border: 1px solid var(--vp-c-divider);
  font-size: 14px;
  font-weight: 600;
  color: var(--vp-c-text-2);
  cursor: pointer;
  transition: all 0.15s ease;
}

.wl-chip-n {
  min-width: 22px;
  padding: 1px 7px;
  border-radius: 999px;
  font-size: 12px;
  background: var(--vp-c-default-soft);
}

.wl-chip.active {
  color: #fff;
  border-color: transparent;
  background: var(--vp-c-text-1);
}

.wl-chip.active.tier-blocker {
  background: var(--wl-blocker);
}

.wl-chip.active.tier-big {
  background: var(--wl-big);
}

.wl-chip.active.tier-papercut {
  background: var(--wl-papercut);
}

.wl-chip.active .wl-chip-n {
  background: rgba(255, 255, 255, 0.25);
}

.dark .wl-chip.active.tier-all {
  color: var(--vp-c-bg);
}

.wl-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(330px, 1fr));
  gap: 16px;
  margin: 0;
  padding: 0;
  list-style: none;
}

.wl-card {
  --wl-tier: var(--wl-big);
  position: relative;
  display: flex;
  flex-direction: column;
  padding: 22px 22px 18px;
  border-radius: 18px;
  border: 1px solid var(--vp-c-divider);
  background: var(--vp-c-bg);
  transition: transform 0.2s ease, box-shadow 0.2s ease, border-color 0.2s ease;
}

.wl-card::before {
  content: '';
  position: absolute;
  inset: 0 auto 0 0;
  width: 5px;
  border-radius: 18px 0 0 18px;
  background: var(--wl-tier);
}

.wl-card:hover {
  transform: translateY(-3px);
  border-color: var(--wl-tier);
  box-shadow: 0 12px 32px -16px var(--wl-tier);
}

.wl-card.tier-blocker {
  --wl-tier: var(--wl-blocker);
}

.wl-card.tier-papercut {
  --wl-tier: var(--wl-papercut);
}

.wl-card-top {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 10px;
}

.wl-num {
  font-size: 28px;
  font-weight: 800;
  line-height: 1;
  color: var(--wl-tier);
  font-variant-numeric: tabular-nums;
}

.wl-tier,
.wl-status {
  padding: 3px 9px;
  border-radius: 999px;
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--wl-tier);
  background: color-mix(in srgb, var(--wl-tier) 14%, transparent);
}

.wl-status {
  margin-left: auto;
  color: var(--vp-c-text-1);
  background: var(--vp-c-default-soft);
}

.wl-status.is-landed {
  color: #fff;
  background: var(--wl-papercut);
}

.wl-card-title {
  margin: 0 0 10px;
  font-size: 18px;
  font-weight: 700;
  line-height: 1.35;
  border: 0;
  padding: 0;
}

.wl-card-body {
  margin: 0 0 10px;
  font-size: 14.5px;
  line-height: 1.6;
  color: var(--vp-c-text-2);
}

.wl-card :deep(code) {
  padding: 1px 5px;
  border-radius: 5px;
  font-size: 0.88em;
  background: var(--vp-c-default-soft);
  overflow-wrap: anywhere;
}

.wl-links {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  margin-top: auto;
  padding-top: 12px;
  border-top: 1px dashed var(--vp-c-divider);
}

.wl-links-label {
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--vp-c-text-3);
  margin-right: 2px;
}

.wl-link {
  padding: 3px 9px;
  border-radius: 8px;
  font-family: var(--vp-font-family-mono);
  font-size: 12px;
  text-decoration: none;
  color: var(--vp-c-text-1);
  background: var(--vp-c-default-soft);
  overflow-wrap: anywhere;
}

.wl-link:hover {
  color: var(--vp-c-brand-1);
}

.wl-pkgs {
  margin-top: 56px;
  padding: 32px;
  border-radius: 24px;
  border: 1px dashed var(--vp-c-divider);
}

.wl-pkgs h2 {
  margin: 0 0 8px;
  font-size: 24px;
  font-weight: 800;
  border: 0;
  padding: 0;
}

.wl-pkgs-intro {
  max-width: 760px;
  margin: 0 0 20px;
  color: var(--vp-c-text-2);
}

.wl-pkgs ul {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(320px, 1fr));
  gap: 12px;
  margin: 0;
  padding: 0;
  list-style: none;
}

.wl-pkgs li {
  padding: 14px 16px;
  border-radius: 14px;
  background: var(--vp-c-bg-soft);
  font-size: 14px;
  line-height: 1.55;
  color: var(--vp-c-text-2);
}

.wl-pkgs li strong {
  display: block;
  margin-bottom: 2px;
  color: var(--vp-c-text-1);
}

@media (max-width: 640px) {
  .wl-hero {
    padding: 28px 22px;
  }

  .wl-stats {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }

  .wl-grid {
    grid-template-columns: 1fr;
  }
}
</style>
