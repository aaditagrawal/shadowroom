#!/usr/bin/env bun
// Checks the GLIBC versions every ELF object of a portable package requires.
//
// Uses ELF version-needs records, not strings or exported symbols. A weak
// imported symbol can still have a mandatory version-needs entry, so symbol
// binding alone is insufficient to establish the minimum runtime ABI.
//   bun scripts/check-linux-abi.ts PACKAGE [--max-glibc 2.28] [--readelf PATH]
//     [--require-bundled LIBRARY]... [--report FILE]
import { closeSync, mkdirSync, openSync, readSync, readdirSync, realpathSync, statSync } from "node:fs"
import { basename, dirname, join, relative } from "node:path"
import { parseArgs } from "node:util"
import { compare } from "./lib"

export type Requirement = { library: string | null; name: string; weak: boolean }
export type Inspection = {
  requires: Requirement[]
  needed_libraries: string[]
  search_paths: string[]
  soname: string | null
}

/** Negative, zero or positive, comparing each number in turn. */
export function compareVersions(a: string, b: string) {
  const [first, second] = [a, b].map((value) => {
    if (!/^\d+(\.\d+)+$/.test(value)) throw new Error(`Invalid GLIBC version: ${value}`)
    return value.split(".").map(Number)
  })
  for (let i = 0; i < Math.max(first.length, second.length); i++) {
    const difference = (first[i] ?? -1) - (second[i] ?? -1)
    if (difference) return difference
  }
  return 0
}

export function requiredVersions(output: string) {
  let needs = false
  let library: string | null = null
  const records: Requirement[] = []
  for (const line of output.split("\n")) {
    if (line.startsWith("Version ") && line.includes("section")) needs = line.startsWith("Version needs section")
    if (!needs) continue
    library = line.match(/\bFile:\s*(\S+)/)?.[1] ?? library
    const match = line.match(/\bName:\s*(GLIBC_[\w.]+)\s+Flags:\s*(\S+)/)
    if (match) records.push({ library, name: match[1], weak: match[2].toUpperCase() === "WEAK" })
  }
  return records
}

export function inspect(path: string, readelf: string): Inspection {
  const result = Bun.spawnSync([readelf, "--wide", "--version-info", "--dynamic", path], {
    env: { ...process.env, LC_ALL: "C" }, // Translated output would not parse.
  })
  if (!result.success) throw new Error(`${readelf} failed for ${path}: ${result.stderr}`)
  const output = result.stdout.toString()
  const all = (pattern: RegExp) => [...output.matchAll(pattern)].map((match) => match[1])
  return {
    requires: requiredVersions(output),
    needed_libraries: all(/\(NEEDED\).*?Shared library: \[([^\]]+)\]/g),
    search_paths: all(/\((?:RUNPATH|RPATH)\).*?\[([^\]]*)\]/g),
    soname: all(/\(SONAME\).*?\[([^\]]+)\]/g)[0] ?? null,
  }
}

function isElf(path: string) {
  const file = openSync(path, "r")
  try {
    const magic = Buffer.alloc(4)
    return readSync(file, magic, 0, 4, 0) === 4 && magic.equals(Buffer.from("\x7fELF", "latin1"))
  } finally {
    closeSync(file)
  }
}

export function audit(
  package_: string, baseline: string, readelf: string, bundles: string[] = [], inspector = inspect,
) {
  const root = realpathSync(package_)
  const whole = statSync(root).isDirectory()
  const base = whole ? root : dirname(root)
  const candidates = whole
    ? readdirSync(root, { recursive: true, withFileTypes: true }).map((entry) => join(entry.parentPath, entry.name)).sort(compare)
    : [root]
  const objects: (Inspection & { path: string; minimum_glibc: string | null; external_libraries: string[] })[] = []
  const errors: string[] = []
  const aliases = new Set<string>()
  const seen = new Set<string>()
  const numeric = /^GLIBC_(\d+(?:\.\d+)+)$/
  for (const candidate of candidates) {
    if (!statSync(candidate, { throwIfNoEntry: false })?.isFile()) continue
    const path = realpathSync(candidate)
    const name = relative(base, path)
    if (name.startsWith("../")) {
      errors.push(`Package file escapes root: ${relative(base, candidate)}`)
      continue
    }
    if (!isElf(path)) continue
    aliases.add(basename(candidate))
    if (seen.has(path)) continue
    seen.add(path)
    const found = inspector(path, readelf)
    if (found.soname) aliases.add(found.soname)
    const hard = found.requires.filter((requirement) => !requirement.weak)
    const versions = hard.flatMap(({ name }) => name.match(numeric)?.[1] ?? []).sort(compareVersions)
    for (const requirement of hard) {
      const version = requirement.name.match(numeric)?.[1]
      if (requirement.name === "GLIBC_PRIVATE") errors.push(`${name}: imports private glibc ABI`)
      else if (!version) errors.push(`${name}: unrecognized required ABI ${requirement.name}`)
      else if (compareVersions(version, baseline) > 0)
        errors.push(`${name}: requires ${requirement.name} from ${requirement.library} (maximum ${baseline})`)
    }
    objects.push({ ...found, path: name, minimum_glibc: versions.at(-1) ?? null, external_libraries: [] })
  }
  if (!objects.length) errors.push("No ELF objects found in package")
  for (const library of bundles)
    if (!aliases.has(library)) errors.push(`Required bundled library missing: ${library}`)
  for (const object of objects)
    object.external_libraries = [...new Set(object.needed_libraries)].filter((name) => !aliases.has(name)).sort(compare)
  return {
    schema: 1,
    maximum_glibc: baseline,
    result: errors.length ? "FAIL" : "PASS",
    objects,
    errors,
    limitations: [
      "Static ABI inspection does not prove kernel, CPU, display, or GPU compatibility.",
      "Libraries loaded by name at runtime must also be inventoried and exercised.",
    ],
  }
}

if (import.meta.main) {
  try {
    const { values, positionals } = parseArgs({
      args: process.argv.slice(2),
      allowPositionals: true,
      options: {
        "max-glibc": { type: "string", default: "2.28" },
        readelf: { type: "string", default: "readelf" },
        "require-bundled": { type: "string", multiple: true, default: [] },
        report: { type: "string" },
      },
    })
    if (positionals.length !== 1) throw new Error("Usage: bun scripts/check-linux-abi.ts PACKAGE [options]")
    const baseline = values["max-glibc"]
    compareVersions(baseline, baseline)
    const readelf = Bun.which(values.readelf)
    if (!readelf) throw new Error("readelf is required")
    const report = audit(positionals[0], baseline, readelf, values["require-bundled"])
    if (values.report) {
      mkdirSync(dirname(values.report), { recursive: true })
      await Bun.write(values.report, JSON.stringify(report, null, 2) + "\n")
    }
    for (const error of report.errors) console.log(error)
    console.log(`${report.result}: inspected ${report.objects.length} ELF objects; GLIBC <= ${baseline}`)
    process.exit(report.errors.length ? 1 : 0)
  } catch (error) {
    console.error(`ABI inspection failed: ${(error as Error).message}`)
    process.exit(2)
  }
}
