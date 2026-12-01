import { defineConfig } from 'vitepress'

export default defineConfig({
  title: 'Tenancy for Laravel Rust',
  description: 'Multi-tenancy for Laravel Rust applications. A community package, inspired by Tenancy for Laravel.',
  cleanUrls: true,
  lastUpdated: true,
  themeConfig: {
    search: { provider: 'local' },
    nav: [
      { text: 'Laravel Rust', link: 'https://laravel.com/rust/docs' },
      { text: 'Tenancy for Laravel (PHP)', link: 'https://tenancyforlaravel.com' },
    ],
    // Sections are added here as their pages are written against the real API.
    sidebar: [
      {
        text: 'Start here',
        items: [{ text: 'Introduction', link: '/' }],
      },
    ],
    footer: {
      message:
        'A community package. Not an official Laravel package, and not affiliated with Laravel or with Tenancy for Laravel.',
    },
  },
})
