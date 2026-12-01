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
      { text: 'Tenancy for Laravel (PHP)', link: 'https://tenancyforlaravel.com' },
    ],
    sidebar: [
      {
        text: 'Start here',
        items: [
          { text: 'Introduction', link: '/' },
          { text: 'Installation', link: '/guide/installation' },
        ],
      },
      {
        text: 'Basics',
        items: [
          { text: 'Shared tables, schemas, or databases', link: '/guide/isolation-modes' },
          { text: 'Tenants', link: '/guide/tenants' },
          { text: 'Running code as a tenant', link: '/guide/running-as-a-tenant' },
          { text: 'Tenant identification', link: '/guide/identification' },
          { text: 'Migrations', link: '/guide/migrations' },
          { text: 'Queues', link: '/guide/queues' },
          { text: 'Cache', link: '/guide/cache' },
          { text: 'Files and URLs', link: '/guide/files-and-urls' },
          { text: 'Impersonating a user', link: '/guide/impersonation' },
          { text: 'Console commands', link: '/guide/commands' },
          { text: 'How tenants are kept apart', link: '/guide/isolation' },
        ],
      },
      {
        text: 'Testing',
        items: [{ text: 'Testing', link: '/guide/testing' }],
      },
      {
        text: 'Background',
        items: [{ text: 'Coming from Tenancy for Laravel', link: '/guide/coming-from-stancl' }],
      },
    ],
    footer: {
      message:
        'A community package. Not an official Laravel package, and not affiliated with Laravel or with Tenancy for Laravel.',
    },
  },
})
