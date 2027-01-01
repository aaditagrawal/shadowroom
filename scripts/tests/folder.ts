import { afterAll } from "bun:test"
import { mkdtempSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"

const made: string[] = []
afterAll(() => made.splice(0).forEach((path) => rmSync(path, { recursive: true, force: true })))

/** A temporary folder with these files, removed after the tests. */
export async function folder(files: Record<string, string> = {}) {
  const root = mkdtempSync(join(tmpdir(), "shadowroom-test-"))
  made.push(root)
  for (const [name, text] of Object.entries(files)) await Bun.write(join(root, name), text)
  return root
}
