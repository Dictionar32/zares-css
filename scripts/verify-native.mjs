#!/usr/bin/env node
// Guard sebelum `npm publish`: pastikan binary native yang ikut terbungkus
//   1. dibangun oleh CI (bukan mesin lokal),
//   2. tidak ada file generik `tailwind-styled-native.node` (salinan build:rust lokal),
//   3. cocok dengan platformnya (magic bytes), dan
//   4. untuk linux-gnu, tidak meminta GLIBC lebih baru dari batas yang ditentukan.
//
// Env:
//   NATIVE_DIR          folder binary (default: <root>/native)
//   NATIVE_GLIBC_MAX    batas GLIBC (default: 2.28)
//   ALLOW_LOCAL_PUBLISH set "1" untuk melewati cek CI (hanya untuk keadaan darurat)
import { execFileSync } from "node:child_process"
import { existsSync, readFileSync, readdirSync } from "node:fs"
import path from "node:path"
import { fileURLToPath } from "node:url"

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..")
const dir = process.env.NATIVE_DIR ?? path.join(root, "native")
const glibcMax = process.env.NATIVE_GLIBC_MAX ?? "2.28"
const errors = []

const cmp = (a, b) => {
  const [x, y] = [a, b].map((v) => v.split(".").map(Number))
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    const d = (x[i] ?? 0) - (y[i] ?? 0)
    if (d) return d
  }
  return 0
}

if (process.env.GITHUB_ACTIONS !== "true" && process.env.ALLOW_LOCAL_PUBLISH !== "1") {
  errors.push(
    "publish hanya boleh dari CI (GITHUB_ACTIONS tidak terdeteksi). " +
      "Binary yang dibangun lokal bergantung pada glibc mesin build."
  )
}

const files = existsSync(dir) ? readdirSync(dir).filter((f) => f.endsWith(".node")) : []
if (files.length === 0) errors.push(`tidak ada binary .node di ${dir}`)

for (const f of files) {
  const full = path.join(dir, f)
  if (f === "tailwind-styled-native.node") {
    errors.push(`${f}: file generik (salinan build:rust lokal) tidak boleh ikut dipublish`)
    continue
  }
  const head = readFileSync(full).subarray(0, 4)
  const hex = head.toString("hex")
  const magicOk = f.includes("linux")
    ? hex === "7f454c46"
    : f.includes("win32")
      ? hex.startsWith("4d5a")
      : f.includes("darwin")
        ? hex === "cffaedfe" || hex === "cafebabe"
        : true
  if (!magicOk) errors.push(`${f}: format file tidak cocok dengan platform di namanya (magic ${hex})`)

  if (f.includes("linux") && f.includes("gnu") && magicOk) {
    let out = ""
    try {
      out = execFileSync("objdump", ["-T", full], { encoding: "utf8", maxBuffer: 64 * 1024 * 1024 })
    } catch {
      errors.push(`${f}: objdump tidak tersedia/gagal, tidak bisa memeriksa versi GLIBC`)
      continue
    }
    const versions = [...out.matchAll(/GLIBC_(\d+(?:\.\d+)+)/g)].map((m) => m[1])
    const max = versions.sort(cmp).at(-1)
    if (max && cmp(max, glibcMax) > 0) {
      errors.push(`${f}: meminta GLIBC_${max} (> batas ${glibcMax}); bangun dengan toolchain glibc lebih lama`)
    } else {
      console.log(`ok  ${f}: GLIBC maks ${max ?? "-"} (batas ${glibcMax})`)
    }
  } else if (magicOk) {
    console.log(`ok  ${f}`)
  }
}

if (errors.length) {
  console.error("\nverify-native GAGAL:")
  for (const e of errors) console.error(`  - ${e}`)
  process.exit(1)
}
console.log("verify-native: semua binary lolos")
