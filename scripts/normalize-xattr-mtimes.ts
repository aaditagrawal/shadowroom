#!/usr/bin/env bun
// Gives the tracked patched-xattr inputs stable modification times without
// changing their bytes, so Cargo can reuse them from a cache.
//
// That cache must use an exact key covering all vendor bytes, Cargo manifests,
// toolchain and build configuration; never use restore fallbacks. Ordinary
// application inputs keep their checkout timestamps and rebuild normally.
import { $ } from "bun"
import { lstatSync, utimesSync } from "node:fs"
import { join } from "node:path"
import { projectRoot } from "./lib"

const epoch = 315532800 // 1980-01-01 UTC.
const listed = await $`git ls-files -z -- vendor/xattr`.cwd(projectRoot).text()
const paths = listed.split("\0").filter(Boolean).map((name) => join(projectRoot, name))
if (!paths.length) throw new Error("No tracked vendor/xattr inputs found")
for (const path of paths) {
  const metadata = lstatSync(path)
  if (!metadata.isFile()) throw new Error(`Expected a regular tracked xattr input: ${path}`)
  utimesSync(path, metadata.atimeMs / 1000, epoch)
}
console.log(`Normalized ${paths.length} tracked xattr input mtimes`)
