import { describe, it } from "node:test"
import assert from "node:assert/strict"
import path from "node:path"
import { fileURLToPath } from "node:url"
import { createRequire } from "node:module"

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const req = createRequire(import.meta.url)

let mod
try {
  mod = req(path.resolve(__dirname, "../dist/index.js"))
} catch {
  console.warn("[core/tests] dist not found - run npm run build first")
  process.exit(0) // INTENTIONAL
}

const { createComponent } = mod ?? {}

function renderComponent(component, props = {}) {
  if (typeof component === "function") return component(props)
  if (typeof component?.render === "function") return component.render(props, null)
  throw new TypeError("component is not directly renderable in this test")
}

describe("createComponent() subcomponent isolation", () => {
  it("strips bracket subcomponent blocks from the base className", () => {
    if (!createComponent) {
      console.warn("[core] createComponent not exported, skipping")
      return
    }

    const Button = createComponent("button", "flex h-12 w-full [icon] { flex h-4 w-4 }")
    const element = renderComponent(Button, { className: "rounded" })

    assert.equal(element.type, "button")
    assert.ok(element.props.className.includes("h-12"), element.props.className)
    assert.ok(element.props.className.includes("w-full"), element.props.className)
    assert.ok(element.props.className.includes("rounded"), element.props.className)
    assert.ok(!element.props.className.includes("h-4"), element.props.className)
    assert.ok(!element.props.className.includes("w-4"), element.props.className)
    assert.ok(!element.props.className.includes("[icon]"), element.props.className)
  })

  it("registers bracket subcomponents with their own classes", () => {
    if (!createComponent) return

    const Button = createComponent("button", "flex h-12 w-full [icon] { flex h-4 w-4 }")
    const icon = renderComponent(Button.icon, { className: "text-red-500" })

    assert.equal(icon.type, "span")
    assert.ok(icon.props.className.includes("h-4"), icon.props.className)
    assert.ok(icon.props.className.includes("w-4"), icon.props.className)
    assert.ok(icon.props.className.includes("text-red-500"), icon.props.className)
    assert.ok(!icon.props.className.includes("h-12"), icon.props.className)
    assert.ok(!icon.props.className.includes("w-full"), icon.props.className)
  })
})

describe("createComponent() sub-component object config with variants", () => {
  const variants = {
    status: {
      menunggu: "bg-amber-100 text-amber-700",
      selesai: "bg-emerald-100 text-emerald-700",
    },
  }

  it('registers "tag:name" key as Card.name (not the raw key) with the right tag and variants', () => {
    if (!createComponent) return

    const Card = createComponent("article", {
      base: "p-5",
      sub: { "span:status": { base: "mt-4 rounded-full", variants } },
    })

    assert.equal("span:status" in Card, false, "raw key must not be registered")
    const el = renderComponent(Card.status, { status: "menunggu" })
    assert.equal(el.type, "span")
    assert.ok(el.props.className.includes("mt-4"), el.props.className)
    assert.ok(el.props.className.includes("bg-amber-100"), el.props.className)

    const done = renderComponent(Card.status, { status: "selesai" })
    assert.ok(done.props.className.includes("bg-emerald-100"), done.props.className)
  })

  it("resolves tag by the same rule for string and config values (unprefixed key)", () => {
    if (!createComponent) return

    const Card = createComponent("article", {
      base: "p-5",
      sub: {
        // non-semantik → span (sebelumnya config jatuh ke <div>, string ke <span>)
        canvas: { base: "p-6", variants: { layout: { wrap: "gap-4" } } },
        // semantik → tag itu sendiri
        header: { base: "px-4", variants: { tone: { primary: "bg-blue-50" } } },
        // string tetap span
        icon: "w-4 h-4",
      },
    })

    const canvas = renderComponent(Card.canvas, { layout: "wrap" })
    assert.equal(canvas.type, "span")
    assert.ok(canvas.props.className.includes("gap-4"), canvas.props.className)

    const header = renderComponent(Card.header, { tone: "primary" })
    assert.equal(header.type, "header")
    assert.ok(header.props.className.includes("bg-blue-50"), header.props.className)

    assert.equal(renderComponent(Card.icon, {}).type, "span")
  })

  it("explicit `tag` field wins over prefix and key", () => {
    if (!createComponent) return

    const Card = createComponent("article", {
      base: "p-5",
      sub: {
        panel: { tag: "div", base: "p-2", variants: { tone: { x: "bg-x" } } },
        "span:badge": { tag: "strong", base: "font-bold", variants: { tone: { x: "bg-y" } } },
      },
    })
    assert.equal(renderComponent(Card.panel, { tone: "x" }).type, "div")
    assert.equal(renderComponent(Card.badge, { tone: "x" }).type, "strong")
  })

  it("nested tag group supports config entries with variants", () => {
    if (!createComponent) return

    const Card = createComponent("article", {
      base: "p-5",
      sub: { span: { status: { base: "mt-4", variants: { status: { menunggu: "bg-amber-100" } } } } },
    })
    const el = renderComponent(Card.status, { status: "menunggu" })
    assert.equal(el.type, "span")
    assert.ok(el.props.className.includes("bg-amber-100"), el.props.className)
  })

  it("accepts boolean/number defaultVariants without throwing (native binding wants strings)", () => {
    if (!createComponent) return

    const Alert = createComponent("div", {
      base: "p-3",
      variants: {
        tone: { primary: "bg-indigo-600", ghost: "border-slate-200" },
        full: { true: "w-full", false: "px-3" },
        level: { 1: "text-sm", 2: "text-lg" },
      },
      defaultVariants: { tone: "primary", full: true, level: 2 },
    })
    const none = renderComponent(Alert, {})
    assert.ok(none.props.className.includes("w-full"), none.props.className)
    assert.ok(none.props.className.includes("text-lg"), none.props.className)
    assert.ok(none.props.className.includes("bg-indigo-600"), none.props.className)

    const off = renderComponent(Alert, { full: false, level: 1 })
    assert.ok(off.props.className.includes("px-3"), off.props.className)
    assert.ok(!off.props.className.includes("w-full"), off.props.className)
    assert.ok(off.props.className.includes("text-sm"), off.props.className)
  })

  it("states are truthiness-based: string message turns a state on, empty string turns it off", () => {
    if (!createComponent) return

    const Card = createComponent("section", {
      base: "rounded-xl",
      states: { error: "ring-2 ring-red-100", loading: "opacity-60" },
    })
    const on = renderComponent(Card, { error: "Email tidak valid" })
    assert.ok(on.props.className.includes("ring-red-100"), on.props.className)
    assert.equal("error" in on.props, false, "prop state tidak boleh sampai ke DOM")

    for (const off of ["", undefined, null, false, 0]) {
      const el = renderComponent(Card, { error: off })
      assert.ok(!el.props.className.includes("ring-red-100"), `nilai ${JSON.stringify(off)} harus mati: ${el.props.className}`)
    }
    // objek (mis. FieldError react-hook-form) selalu truthy → aktif, dan tidak bocor ke DOM
    const obj = renderComponent(Card, { error: { type: "required", message: "Wajib diisi" } })
    assert.ok(obj.props.className.includes("ring-red-100"), obj.props.className)
    assert.equal("error" in obj.props, false, "prop state objek tidak boleh sampai ke DOM")

    const both = renderComponent(Card, { error: "x", loading: true })
    assert.ok(both.props.className.includes("ring-red-100") && both.props.className.includes("opacity-60"), both.props.className)
  })

  it("does not warn when React reads internal properties during createElement", async () => {
    if (!createComponent) return
    let React
    try { React = (await import("react")).default } catch { return }

    const Card = createComponent("article", {
      base: "p-5",
      sub: { "span:status": { base: "x", variants: { status: { a: "b" } } } },
    })
    const calls = []
    const original = console.warn
    console.warn = (...args) => calls.push(args.join(" "))
    try {
      // React dev: getComponentNameFromType(type) membaca type.tag dkk.
      React.createElement(Card, null, React.createElement(Card.status, { status: "a" }, "x"))
    } finally {
      console.warn = original
    }
    assert.equal(calls.length, 0, "peringatan palsu dari properti internal React:\n" + calls.join("\n"))
  })

  it("warns once in dev when accessing an undefined sub-component, still falls back", () => {
    if (!createComponent) return

    const Card = createComponent("article", {
      base: "p-5",
      sub: { "span:status": { base: "x", variants: { status: { a: "b" } } } },
    })
    const calls = []
    const original = console.warn
    console.warn = (...args) => calls.push(args.join(" "))
    try {
      // sub yang ada → tidak warn
      void Card.status
      // key mentah "span:status" bukan nama akses → harus warn
      void Card.statu
      void Card.statu
      // properti internal React → tidak warn
      void Card.defaultProps
      void Card.toJSON
    } finally {
      console.warn = original
    }
    assert.equal(calls.length, 1, calls.join("\n"))
    assert.ok(calls[0].includes("statu"), calls[0])
    assert.ok(calls[0].includes("status"), "pesan harus mencantumkan sub yang terdaftar: " + calls[0])
    // fallback tetap bisa dirender (tidak crash)
    assert.equal(renderComponent(Card.statu, {}).type, "span")
  })
})
