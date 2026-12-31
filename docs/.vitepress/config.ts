import { defineConfig } from 'vitepress'

export default defineConfig({
  title: 'Tenancy for Laravel Rust',
  description: 'Multi-tenancy for Laravel Rust applications. A community package, inspired by Tenancy for Laravel.',
  // The site is published at https://sitefinitysteve.github.io/tenancy-laravel-rust/.
  base: '/tenancy-laravel-rust/',
  cleanUrls: true,
  lastUpdated: true,
  themeConfig: {
    search: { provider: 'local' },
    nav: [
      { text: 'Framework parity', link: '/wishlist' },
      { text: 'Laravel Rust', link: 'https://laravel.com/rust/docs' },
      { text: 'crates.io', link: 'https://crates.io/crates/tenancy-laravel-rust' },
    ],
    socialLinks: [{ icon: 'github', link: 'https://github.com/sitefinitysteve/tenancy-laravel-rust' }],
    editLink: {
      pattern: 'https://github.com/sitefinitysteve/tenancy-laravel-rust/edit/main/docs/:path',
      text: 'Edit this page on GitHub',
    },
    sidebar: [
      // Groups and order follow Tenancy for Laravel's v3 docs, so the sidebar feels familiar.
      // The pages about stancl/tenancy itself come last.
      {
        text: 'Introduction',
        items: [
          { text: 'Introduction', link: '/' },
          { text: 'Installation', link: '/guide/installation' },
          { text: 'Agent skills', link: '/guide/agent-skills' },
          { text: 'Upgrading', link: '/guide/upgrade' },
          { text: 'Upgrading with an agent', link: '/guide/upgrade-with-an-agent' },
        ],
      },
      {
        text: 'Concepts',
        items: [
          { text: 'Tenants', link: '/guide/tenants' },
          { text: 'Provisioning tenants', link: '/guide/provisioning' },
          { text: 'Shared tables, schemas, or databases', link: '/guide/isolation-modes' },
          { text: 'Running code as a tenant', link: '/guide/running-as-a-tenant' },
          { text: 'The central application', link: '/guide/central' },
          { text: 'How tenants are kept apart', link: '/guide/isolation' },
          { text: 'The tests behind each guarantee', link: '/guide/proof' },
          { text: "How it's built and checked", link: '/guide/how-its-built' },
          { text: 'Design decisions', link: '/guide/design' },
          { text: 'User impersonation', link: '/guide/impersonation' },
        ],
      },
      {
        text: 'Database providers',
        items: [
          { text: 'Platform support and Laravel Cloud', link: '/guide/platforms' },
          { text: 'Neon', link: '/guide/neon' },
          { text: 'PlanetScale PostgreSQL', link: '/guide/planetscale' },
          { text: 'Supabase', link: '/guide/supabase' },
        ],
      },
      {
        text: 'Identifying tenants',
        items: [{ text: 'Tenant identification', link: '/guide/identification' }],
      },
      {
        text: 'Tenant data',
        items: [
          { text: 'Migrations', link: '/guide/migrations' },
          { text: 'Queues', link: '/guide/queues' },
          { text: 'Queue cache (optional)', link: '/guide/queue-cache' },
          { text: 'Cache', link: '/guide/cache' },
          { text: 'Broadcasting', link: '/guide/broadcasting' },
          { text: 'Search', link: '/guide/search' },
          { text: 'Files and URLs', link: '/guide/files-and-urls' },
          { text: 'Syncing resources', link: '/guide/syncing' },
        ],
      },
      {
        text: 'Digging deeper',
        items: [
          { text: 'Testing', link: '/guide/testing' },
          { text: 'Console commands', link: '/guide/commands' },
        ],
      },
      {
        // Last, so the docs read as their own package first. Only stancl/tenancy users need these.
        text: 'stancl/tenancy',
        items: [
          { text: 'Coming from stancl/tenancy', link: '/guide/coming-from-stancl' },
          { text: 'Versus stancl/tenancy', link: '/guide/feature-parity' },
        ],
      },
    ],
    footer: {
      message:
        'A community package. Not an official Laravel package, and not affiliated with Laravel or with Tenancy for Laravel.',
    },
  },
})
