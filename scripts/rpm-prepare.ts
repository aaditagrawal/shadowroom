#!/usr/bin/env bun
// Generates RPM metadata from an exact source archive and locked Cargo metadata,
// then prints the package version.
//   bun scripts/rpm-prepare.ts --source DIR --metadata FILE --output DIR
//     --source-sha SHA --source-epoch SECONDS [--release N]
import { mkdirSync } from "node:fs"
import { join } from "node:path"
import { parseArgs } from "node:util"
import { compare, readToml, sha256 } from "./lib"

type Options = {
  source: string; metadata: any; output: string
  release: string; sourceSha: string; sourceEpoch: number
}

export async function prepare({ source, metadata, output, release, sourceSha, sourceEpoch }: Options) {
  const { name, version } = (await readToml(join(source, "Cargo.toml"))).package
  if (name !== "shadowroom" || !/^\d+\.\d+\.\d+$/.test(version))
    throw new Error("RPM packaging requires Shadowroom with a stable numeric version")
  if (!/^[1-9]\d*$/.test(release)) throw new Error("RPM release must be a positive integer")
  if (!/^[0-9a-f]{40,64}$/.test(sourceSha)) throw new Error("RPM provenance requires the full source commit SHA")
  if (!Number.isSafeInteger(sourceEpoch)) throw new Error("RPM provenance requires the source commit time")
  const resolved = new Set(metadata.resolve.nodes.map((node: any) => node.id))
  // Bundled non-crate assets: fonts, icons and the closed-eye models (MIT YuNet).
  const licenses = new Set(["Apache-2.0", "CC-BY-4.0", "OFL-1.1", "MIT"])
  let rust = [1, 89, 0]
  const inventory: { name: string; version: string; license: string }[] = []
  for (const dependency of metadata.packages) {
    if (!resolved.has(dependency.id)) continue
    const license = (dependency.license ?? "").replaceAll("/", " OR ").split(/\s+/).filter(Boolean).join(" ")
    if (!license || !/^[A-Za-z0-9().+ -]+$/.test(license))
      throw new Error(`Missing or unsafe license expression for ${dependency.name}`)
    licenses.add(license)
    if (dependency.rust_version) {
      const needs = [0, 1, 2].map((i) => Number(dependency.rust_version.split(".")[i] ?? 0))
      const differs = needs.findIndex((part, i) => part !== rust[i])
      if (differs >= 0 && needs[differs] > rust[differs]) rust = needs
    }
    inventory.push({ name: dependency.name, version: dependency.version, license })
  }
  const provenance = {
    source_commit: sourceSha,
    source_date_epoch: sourceEpoch,
    package_version: version,
    rpm_release: release,
    cargo_lock_sha256: await sha256(join(source, "Cargo.lock")),
    minimum_rust: rust.join("."),
    dependency_inventory_scope:
      "Resolved Linux desktop build/development superset; not every entry is linked into the binaries",
    dependency_licenses: inventory.sort((a, b) => compare(a.name, b.name) || compare(a.version, b.version)),
    optional_codecs: "System-provided; no bundled libheif/libde265/LibRaw runtime",
  }
  const [, weekday, day, month, year] = new Date(sourceEpoch * 1000).toUTCString().match(/^(\w+), (\d+) (\w+) (\d+)/)!
  const values: Record<string, string> = {
    VERSION: version,
    RELEASE: release,
    LICENSES: [...licenses].sort(compare).map((item) => `(${item})`).join(" AND "),
    RUST_VERSION: provenance.minimum_rust,
    SOURCE_SHA: sourceSha,
    CHANGELOG_DATE: `${weekday} ${month} ${day} ${year}`,
  }
  let spec = await Bun.file(join(source, "packaging/rpm/shadowroom.spec.in")).text()
  for (const [key, value] of Object.entries(values)) spec = spec.replaceAll(`@${key}@`, () => value)
  if (/@[A-Z_]+@/.test(spec)) throw new Error("Unexpanded RPM template placeholders")
  mkdirSync(output, { recursive: true })
  await Bun.write(join(output, "shadowroom.spec"), spec)
  await Bun.write(join(output, "SOURCE-PROVENANCE.json"), JSON.stringify(provenance, null, 2) + "\n")
  return version as string
}

if (import.meta.main) {
  const text = { type: "string" } as const
  const { values } = parseArgs({
    args: process.argv.slice(2),
    options: {
      source: text, metadata: text, output: text, "source-sha": text, "source-epoch": text,
      release: { type: "string", default: "1" },
    },
  })
  const { source, metadata, output, release } = values
  if (!source || !metadata || !output || !values["source-sha"] || !values["source-epoch"])
    throw new Error("--source, --metadata, --output, --source-sha and --source-epoch are required")
  console.log(await prepare({
    source, output, release,
    metadata: await Bun.file(metadata).json(),
    sourceSha: values["source-sha"],
    sourceEpoch: Number(values["source-epoch"]),
  }))
}
