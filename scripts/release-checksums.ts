#!/usr/bin/env bun
// Writes portable SHA-256 sidecars and a combined manifest for release archives.
//   bun scripts/release-checksums.ts DIRECTORY
import { readdirSync, statSync } from "node:fs"
import { join } from "node:path"
import { sha256 } from "./lib"

const [directory] = process.argv.slice(2)
if (!directory) throw new Error("Usage: bun scripts/release-checksums.ts DIRECTORY")
const artifacts = readdirSync(directory)
  .filter((name) => /\.(tar\.gz|zip|AppImage|rpm)$/.test(name) || name === "BUILD-PROVENANCE.json")
  .filter((name) => statSync(join(directory, name)).isFile())
  .sort()
if (!artifacts.length) {
  console.error("No release archives found")
  process.exit(1)
}
let manifest = ""
for (const name of artifacts) {
  const entry = `${await sha256(join(directory, name))}  ${name}\n`
  await Bun.write(join(directory, `${name}.sha256`), entry)
  manifest += entry
}
await Bun.write(join(directory, "SHA256SUMS"), manifest)
console.log(`Checksummed ${artifacts.length} release artifacts`)
