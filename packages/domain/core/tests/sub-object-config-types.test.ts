// Type-test: sub-component object config (key "tag:name", key polos, grup per tag,
// field `tag`). Dijalankan lewat `npm run check` (tsconfig.typecheck.json).
// Tag dan props yang diinferensi HARUS selaras dengan resolveSubEntry() di
// createComponent.ts dan parse_sub_map di native/src/domain/transform.rs.
import { tw } from "../src/index"

// ── "tag:name" + variants (bentuk yang dipakai di dokumentasi) ──────────────
const Card = tw.article({
  base: "p-5",
  sub: {
    "span:status": {
      base: "rounded-full",
      variants: { status: { menunggu: "a", diproses: "b", selesai: "c" } },
    },
  },
})
Card.status({ status: "menunggu" })
// @ts-expect-error nilai variant tidak valid harus ditolak
Card.status({ status: "invalid" })

// ── grup per tag dengan config (dulu: Property 'status' does not exist) ─────
const Grouped = tw.article({
  base: "p-5",
  sub: { span: { status: { base: "x", variants: { status: { menunggu: "a", selesai: "c" } } } } },
})
Grouped.status({ status: "selesai" })
// @ts-expect-error nilai variant tidak valid harus ditolak pada bentuk grup
Grouped.status({ status: "invalid" })

// ── key polos non-semantik + variants → span (bukan div) ────────────────────
const Plain = tw.div({
  base: "x",
  sub: { canvas: { base: "p-6", variants: { layout: { wrap: "g", column: "f" } } } },
})
Plain.canvas({ layout: "wrap" })
// @ts-expect-error canvas dirender <span> → tidak punya href
Plain.canvas({ layout: "wrap", href: "/x" })

// ── prefix "a:" + variants → <a> ────────────────────────────────────────────
const Linked = tw.div({
  base: "x",
  sub: { "a:link": { base: "p", variants: { tone: { primary: "g", muted: "f" } } } },
})
Linked.link({ href: "/x", tone: "primary" })

// ── key polos semantik + variants → tag itu sendiri ─────────────────────────
const Semantic = tw.div({
  base: "x",
  sub: { header: { base: "p", variants: { tone: { primary: "g" } } } },
})
Semantic.header({ tone: "primary" })

// ── field `tag` eksplisit ───────────────────────────────────────────────────
// Literal (`as const`) → props persis sesuai tag.
const Exact = tw.div({
  base: "x",
  sub: { link: { tag: "a" as const, base: "p", variants: { tone: { primary: "g" } } } },
})
Exact.link({ href: "/x", tone: "primary" })
// @ts-expect-error variant tidak valid tetap ditolak
Exact.link({ href: "/x", tone: "nope" })

// Tanpa `as const` TypeScript melebarkan `tag` jadi string → props dilonggarkan,
// tapi props variant tetap diketatkan.
const Widened = tw.div({
  base: "x",
  sub: { link: { tag: "a", base: "p", variants: { tone: { primary: "g" } } } },
})
Widened.link({ href: "/x", tone: "primary" })
// @ts-expect-error variant tidak valid tetap ditolak walau tag melebar
Widened.link({ href: "/x", tone: "nope" })
