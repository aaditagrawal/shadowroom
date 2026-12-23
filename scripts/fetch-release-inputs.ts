#!/usr/bin/env bun
// Fetches only the public release inputs pinned in packaging/release-inputs.json.
//   bun scripts/fetch-release-inputs.ts --output DIR [--kind codecs|appimage|blood-linux-x86_64|all]
import { existsSync, mkdirSync, renameSync, rmSync } from "node:fs"
import { join } from "node:path"
import { parseArgs } from "node:util"
import { projectRoot, sha256 } from "./lib"

const kinds = ["codecs", "appimage", "blood-linux-x86_64", "all"]
const { values } = parseArgs({
  args: process.argv.slice(2),
  options: { kind: { type: "string", default: "all" }, output: { type: "string" } },
})
const { kind, output } = values
if (!output || !kinds.includes(kind)) {
  console.error(`Usage: bun scripts/fetch-release-inputs.ts --output DIR [--kind ${kinds.join("|")}]`)
  process.exit(2)
}
const manifest = join(projectRoot, "packaging/release-inputs.json")
mkdirSync(output, { recursive: true })

async function download(url: string, expected: string, temporary: string) {
  const response = await fetch(url, {
    headers: { "User-Agent": "Shadowroom-release" },
    signal: AbortSignal.timeout(300_000),
  })
  if (!response.ok) throw new Error(`HTTP ${response.status} for ${url}`)
  if (!response.url.startsWith("https://")) throw new Error("Refusing a non-HTTPS download redirect")
  await Bun.write(temporary, response)
  if ((await sha256(temporary)) !== expected) throw new Error(`SHA-256 mismatch for ${url}`)
}

for (const entry of (await Bun.file(manifest).json()).inputs) {
  // `all` leaves out the Blood compiler, which nothing ships.
  if (kind === "all" ? entry.kind.startsWith("blood-") : entry.kind !== kind) continue
  const target = join(output, entry.name)
  if (existsSync(target) && (await sha256(target)) === entry.sha256) {
    console.log(`Verified cached ${entry.name}`)
    continue
  }
  const temporary = `${target}.${process.pid}.part`
  for (let attempt = 1; ; attempt++) {
    try {
      await download(entry.url, entry.sha256, temporary)
      renameSync(temporary, target)
      console.log(`Downloaded and verified ${entry.name}`)
      break
    } catch (error) {
      if (attempt === 3) throw error
      await Bun.sleep(attempt * 1000)
    } finally {
      rmSync(temporary, { force: true })
    }
  }
}
await Bun.write(join(output, "release-inputs.json"), Bun.file(manifest))
