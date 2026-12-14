import DefaultTheme from 'vitepress/theme'
import type { Theme } from 'vitepress'
import Wishlist from './Wishlist.vue'
import './custom.css'

export default {
  extends: DefaultTheme,
  enhanceApp({ app }) {
    app.component('Wishlist', Wishlist)
  },
} satisfies Theme
