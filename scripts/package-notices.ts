#!/usr/bin/env bun
// Collects local license notices; never downloads dependencies or runs builds.
//   bun scripts/package-notices.ts DIRECTORY --cargo PATH [--features LIST]
//     [--manifest-path FILE] [--target TRIPLE]
import { cpSync, existsSync, lstatSync, mkdirSync, readdirSync, realpathSync, statSync } from "node:fs"
import { dirname, join, relative, resolve } from "node:path"
import { parseArgs } from "node:util"
import { compare, projectRoot as project } from "./lib"

const { values, positionals } = parseArgs({
  args: process.argv.slice(2),
  allowPositionals: true,
  options: {
    cargo: { type: "string" },
    features: { type: "string", default: "desktop" },
    "manifest-path": { type: "string" },
    target: { type: "string" },
  },
})
const { cargo, features } = values
if (positionals.length !== 1 || !cargo) {
  console.error("Usage: bun scripts/package-notices.ts DIRECTORY --cargo PATH [--features LIST]")
  process.exit(2)
}
const destination = resolve(positionals[0])
const manifest = values["manifest-path"] && resolve(values["manifest-path"])
const legal = join(destination, "licenses")
mkdirSync(destination, { recursive: true })
mkdirSync(legal)

const copy = (from: string, to: string) => {
  mkdirSync(dirname(to), { recursive: true })
  cpSync(from, to, { preserveTimestamps: true })
}
for (const name of ["LICENSE", "THIRD_PARTY_NOTICES.md", "Cargo.lock"])
  copy(manifest && name === "Cargo.lock" ? join(dirname(manifest), name) : join(project, name), join(destination, name))
copy(join(project, "assets/icons/LICENSE"), join(legal, "Codicons-CC-BY-4.0.txt"))
copy(join(project, "assets/icons/README.md"), join(legal, "icons/README.md"))
copy(join(project, "assets/icons/shadowroom/trash-restore.svg"), join(legal, "icons/trash-restore.svg"))
for (const family of ["dmsans", "dmmono", "geistmono"])
  copy(join(project, "assets/fonts", family, "OFL.txt"), join(legal, "fonts", family, "OFL.txt"))
for (const name of ["README.md", "LICENSE-YuNet-MIT.txt", "LICENSE-MediaPipe-Apache-2.0.txt"])
  copy(join(project, "assets/models", name), join(legal, "models", name))
for (const name of readdirSync(join(project, "kernels/licenses")))
  copy(join(project, "kernels/licenses", name), join(legal, "blood", name))
for (const name of ["LICENSE-MIT", "LICENSE-APACHE", "SHADOWROOM-PATCH.md"])
  copy(join(project, "vendor/xattr", name), join(legal, "xattr", name))

function run(...command: string[]) {
  const result = Bun.spawnSync(command, {
    cwd: project, stderr: "inherit", env: { ...process.env, RUSTUP_AUTO_INSTALL: "0" },
  })
  if (!result.success) throw new Error(`${command[1]} failed with status ${result.exitCode}`)
  return result.stdout.toString()
}
const target = values.target ?? run(cargo, "-vV").match(/^host: (.+)$/m)![1]
const metadata = JSON.parse(run(
  cargo, "metadata", "--offline", "--locked", "--format-version", "1", "--filter-platform", target,
  ...(features ? ["--features", features] : []),
  ...(manifest ? ["--manifest-path", manifest] : []),
))
const resolved = new Set(metadata.resolve.nodes.map((node: any) => node.id))
const isFile = (path: string) => lstatSync(path).isFile()

/** License files of a package, sorted, relative to its directory. */
function notices(source: string, declared?: string) {
  const found = new Set<string>()
  const walk = (directory: string, licensed: boolean) => {
    for (const entry of readdirSync(join(source, directory), { withFileTypes: true })) {
      const path = join(directory, entry.name)
      if (entry.isDirectory()) {
        if (![".git", "target", "node_modules"].includes(entry.name))
          walk(path, licensed || /^licen[sc]es$/i.test(entry.name))
      } else if (entry.isFile() && (licensed || /^(licen[sc]e|copying|copyright|notice)/i.test(entry.name)))
        found.add(path)
    }
  }
  walk("", false)
  if (declared) {
    const path = join(source, declared)
    if (statSync(path, { throwIfNoEntry: false })?.isFile() && !relative(source, realpathSync(path)).startsWith(".."))
      found.add(relative(source, path))
  }
  return [...found].sort(compare)
}

const own = new Set(["shadowroom", "shadowroom-reference"])
const packages = metadata.packages
  .filter((item: any) => resolved.has(item.id) && !own.has(item.name) && item.id !== metadata.resolve.root)
  .sort((a: any, b: any) => compare(a.name, b.name) || compare(a.version, b.version))
const inventory = []
for (const item of packages) {
  const id = `${item.name}-${item.version}`
  const directory = join(legal, "dependencies", id)
  if (existsSync(directory)) throw new Error(`Duplicate package identity requires manual notices: ${id}`)
  const source = realpathSync(dirname(item.manifest_path))
  const files: string[] = []
  const add = (from: string, to: string) => {
    copy(from, to)
    files.push(relative(legal, to))
  }
  for (const path of notices(source, item.license_file)) add(join(source, path), join(directory, path))
  const supplemental = join(project, "assets/licenses/dependencies", id)
  const extra = existsSync(supplemental)
  if (extra)
    for (const name of (readdirSync(supplemental, { recursive: true }) as string[]).sort(compare))
      if (isFile(join(supplemental, name))) add(join(supplemental, name), join(directory, "upstream", name))
  inventory.push({
    name: item.name,
    version: item.version,
    license: item.license ?? null,
    authors: item.authors ?? [],
    repository: item.repository ?? null,
    source: item.source ?? null,
    notice_files: files,
    notice_status: extra
      ? "supplemental material; see upstream/SOURCES.json"
      : files.length ? "collected from crate archive" : "no separate notice file in crate archive",
  })
}
await Bun.write(join(legal, "dependencies.json"), JSON.stringify(inventory, null, 2) + "\n")
const missing = inventory.filter((item) => !item.notice_files.length).length
console.log(
  `Collected notices for ${inventory.length} resolved dependency packages; ` +
    `${missing} without collected notice material (see inventory/provenance).`,
)
