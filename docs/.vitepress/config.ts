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
      { text: 'Laravel Rust', link: 'https://laravel.com/rust/docs' },
    ],
    socialLinks: [{ icon: 'github', link: 'https://github.com/sitefinitysteve/tenancy-laravel-rust' }],
    editLink: {
      pattern: 'https://github.com/sitefinitysteve/tenancy-laravel-rust/edit/main/docs/:path',
      text: 'Edit this page on GitHub',
    },
    sidebar: [
      // Groups and order follow Tenancy for Laravel's v3 docs, so the sidebar feels familiar.
      {
        text: 'Introduction',
        items: [
          { text: 'Introduction', link: '/' },
          { text: 'Installation', link: '/guide/installation' },
          { text: 'Coming from Tenancy for Laravel', link: '/guide/coming-from-stancl' },
          { text: 'Feature parity with v4', link: '/guide/feature-parity' },
        ],
      },
      {
        text: 'Concepts',
        items: [
          { text: 'Tenants', link: '/guide/tenants' },
          { text: 'Shared tables, schemas, or databases', link: '/guide/isolation-modes' },
          { text: 'Running code as a tenant', link: '/guide/running-as-a-tenant' },
          { text: 'The central application', link: '/guide/central' },
          { text: 'How tenants are kept apart', link: '/guide/isolation' },
          { text: 'Design decisions', link: '/guide/design' },
          { text: 'User impersonation', link: '/guide/impersonation' },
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
          { text: 'Cache', link: '/guide/cache' },
          { text: 'Files and URLs', link: '/guide/files-and-urls' },
        ],
      },
      {
        text: 'Digging deeper',
        items: [
          { text: 'Testing', link: '/guide/testing' },
          { text: 'Console commands', link: '/guide/commands' },
        ],
      },
    ],
    footer: {
      message:
        'A community package. Not an official Laravel package, and not affiliated with Laravel or with Tenancy for Laravel.',
    },
  },
})
