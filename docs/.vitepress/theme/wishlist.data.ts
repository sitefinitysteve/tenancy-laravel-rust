// Reads FRAMEWORK-WISHLIST.md at the repo root, so the raw file and the page never drift apart.
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

const file = fileURLToPath(new URL('../../../FRAMEWORK-WISHLIST.md', import.meta.url))

export interface Wish {
  n: number
  title: string
  tier: 'blocker' | 'big' | 'papercut'
  status: 'open' | 'planned' | 'not_planned' | 'landed'
  body: string[]
  links: string[]
}

export interface Pkg {
  name: string
  why: string
}

export interface Wishlist {
  intro: string[]
  wishes: Wish[]
  packages: Pkg[]
  packagesIntro: string
}

function paragraphs(text: string): string[] {
  return text
    .split(/\n\s*\n/)
    .map((p) => p.replace(/\s*\n\s*/g, ' ').trim())
    .filter((p) => p && !p.startsWith('<!--') && !p.startsWith('---'))
}

export default {
  watch: [file],
  load(): Wishlist {
    const md = readFileSync(file, 'utf8')
    const [main, pkgPart = ''] = md.split(/^## Packages we'll need as crates\s*$/m)
    const chunks = main.split(/^### /m)
    const intro = paragraphs(chunks[0].replace(/^# .*$/m, ''))

    const wishes: Wish[] = chunks.slice(1).map((chunk) => {
      const [heading, ...rest] = chunk.split('\n')
      const m = heading.match(/^(\d+)\.\s+(.+)$/)
      if (!m) {
        throw new Error(`Bad wishlist heading: ${heading}`)
      }
      const text = rest.join('\n')
      const meta = text.match(/<!--\s*tier:\s*(\w+)\s*·\s*status:\s*(\w+)\s*-->/)
      const links = [...text.matchAll(/^https?:\/\/\S+$/gm)].map((l) => l[0])
      const body = paragraphs(text.replace(/^https?:\/\/\S+$/gm, ''))
      return {
        n: Number(m[1]),
        title: m[2].trim(),
        tier: (meta?.[1] ?? 'big') as Wish['tier'],
        status: (meta?.[2] ?? 'open') as Wish['status'],
        body,
        links,
      }
    })

    const pkgParas = paragraphs(pkgPart.replace(/^- .*$/gm, ''))
    const packages: Pkg[] = [...pkgPart.matchAll(/^- \*\*(.+?)\*\*,?\s*(.+)$/gm)].map((p) => ({
      name: p[1],
      why: p[2].replace(/^for\s+/, '').replace(/^./, (c) => c.toUpperCase()),
    }))

    return { intro, wishes, packages, packagesIntro: pkgParas[0] ?? '' }
  },
}
