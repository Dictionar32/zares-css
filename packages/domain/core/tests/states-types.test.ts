// Type-test: props state menerima boolean maupun nilai truthy (string pesan, angka, null,
// objek non-array seperti FieldError). Dijalankan lewat `npm run check`.
import { tw } from "../src/index"

const Card = tw.section({
  base: "rounded-xl border",
  states: { error: "ring-2 ring-red-100", loading: "opacity-60" },
})

// Bentuk mirip `FieldError` react-hook-form (interface, bukan type alias).
interface FieldErrorLike {
  type: string
  message?: string
  ref?: unknown
}

declare const errorMsg: string | undefined
declare const maybeNull: string | null
declare const fieldError: FieldErrorLike | undefined

Card({ error: true })
Card({ error: false })
Card({ error: errorMsg })          // string | undefined (mis. pesan validasi)
Card({ error: maybeNull })         // string | null
Card({ error: "Email tidak valid" })
Card({ loading: 0 })
Card({ error: errorMsg, loading: true })
Card({ error: fieldError })        // FieldError | undefined → aktif bila ada error
Card({ error: { message: "x" } })  // object literal

// @ts-expect-error nama state salah eja tetap ditolak
Card({ eror: true })
// @ts-expect-error array ditolak: [] itu truthy sehingga menyalakan state diam-diam
Card({ error: [] })
// @ts-expect-error Set juga iterable → ditolak
Card({ error: new Set<string>() })
// @ts-expect-error simbol bukan nilai state yang valid
Card({ error: Symbol("x") })
