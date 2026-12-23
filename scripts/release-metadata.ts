#!/usr/bin/env bun
// Validates that the release tag, manifest and lockfiles agree, without Cargo.
import { $ } from "bun"
import { appendFileSync } from "node:fs"
import { join } from "node:path"
import { projectRoot, readToml } from "./lib"

export async function validateLockfiles(root: string, version: string) {
  for (const relative of ["Cargo.lock", "tools/compat-desktop/Cargo.lock"]) {
    const { package: packages } = await readToml(join(root, relative))
    const versions = packages.filter((p: any) => p.name === "shadowroom").map((p: any) => p.version)
    if (versions.length !== 1 || versions[0] !== version)
      throw new Error(
        `${relative}: shadowroom version ${JSON.stringify(versions)} must match ` +
          `Cargo.toml ${version}; refresh this lockfile before releasing`,
      )
  }
}

if (import.meta.main) {
  try {
    const { version } = (await readToml(join(projectRoot, "Cargo.toml"))).package
    await validateLockfiles(projectRoot, version)
    const tag = process.env.GITHUB_REF_NAME ?? ""
    if (process.env.GITHUB_REF_TYPE === "tag" && tag !== `v${version}`)
      throw new Error(`Release tag ${tag} must match Cargo.toml v${version}`)
    const git = async (...args: string[]) => (await $`git ${args}`.cwd(projectRoot).text()).trim()
    const values = {
      version,
      commit: await git("rev-parse", "HEAD"),
      source_date_epoch: await git("show", "-s", "--format=%ct", "HEAD"),
    }
    if (process.env.GITHUB_OUTPUT)
      appendFileSync(process.env.GITHUB_OUTPUT, Object.entries(values).map(([k, v]) => `${k}=${v}\n`).join(""))
    console.log(JSON.stringify(values))
  } catch (error) {
    console.error((error as Error).message)
    process.exit(1)
  }
}
