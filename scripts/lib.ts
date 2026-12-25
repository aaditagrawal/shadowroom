// Shared by the build and release scripts.
import { resolve } from "node:path"

export const projectRoot = resolve(import.meta.dir, "..")

/** The SHA-256 of a file, read in pieces: release archives are large. */
export async function sha256(path: string) {
  const hasher = new Bun.CryptoHasher("sha256")
  for await (const chunk of Bun.file(path).stream()) hasher.update(chunk)
  return hasher.digest("hex")
}

export const readToml = async (path: string) => Bun.TOML.parse(await Bun.file(path).text()) as any

/** Sorts by code unit, the same on every machine. */
export const compare = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0)
