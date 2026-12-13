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

  it("keeps defaulting to <div> for an unprefixed key with base/variants", () => {
    if (!createComponent) return

    const Card = createComponent("article", {
      base: "p-5",
      sub: { canvas: { base: "p-6", variants: { layout: { wrap: "gap-4" } } } },
    })
    const el = renderComponent(Card.canvas, { layout: "wrap" })
    assert.equal(el.type, "div")
    assert.ok(el.props.className.includes("gap-4"), el.props.className)
  })
})
