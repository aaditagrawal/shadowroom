import { afterEach, beforeEach, expect, test } from "bun:test"
import { appendFileSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"

const repo = resolve(import.meta.dir, "../..")
let root: string
const page = () => readFileSync(join(root, "docs/guide/index.html"), "utf8")
const append = (file: string, text: string) => appendFileSync(join(root, file), "\n\n" + text + "\n")

beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), "shadowroom-guide-"))
  for (const dir of ["docs/guide", "scripts", "packaging"]) mkdirSync(join(root, dir), { recursive: true })
  for (const pattern of ["docs/guide/*.md", "scripts/build-guide.ts", "scripts/guide.ts", "scripts/guide-*.html", "packaging/shadowroom.svg"]) {
    for (const file of new Bun.Glob(pattern).scanSync(repo)) copyFileSync(join(repo, file), join(root, file))
  }
})
afterEach(() => rmSync(root, { recursive: true }))

function build(...args: string[]) {
  const result = Bun.spawnSync([process.execPath, "scripts/build-guide.ts", ...args], { cwd: root })
  if (result.exitCode !== 0) throw new Error(result.stderr.toString())
}

test("keep navigation examples in code", () => {
  append("docs/guide/review.md", "```md\n[A](a) · [B](b)\n[Next →](review.md)\n```")
  build()
  expect(page()).toContain("[A](a) · [B](b)\n[Next →](review.md)")
})

test("keep link-led instructions in prose but omit chapter navigation", () => {
  append("docs/guide/review.md", "[A](import.md) · explanation")
  build()
  expect(page()).toContain('<a href="#import">A</a> · explanation')
  expect(page()).not.toContain('<a href="#start">User guide</a> · ')
})

for (const block of ["~~~\n## Example\n~~~", "  ```\n## Example\n  ```", "````\n```\n## Example\n````", "```\n```sh\n## Example\n```"]) {
  test(`only a matching fence ends ${JSON.stringify(block)}`, () => {
    append("docs/guide/import.md", block + "\n\n## After")
    build()
    expect(page()).toContain("## Example")
    expect(page()).not.toContain('id="import--example"')
    expect(page()).toContain('id="import--after"')
  })
}

test("route local links within the offline page and leave other paths alone", () => {
  append("docs/guide/import.md", "[Start](./README.md) [Keys](./review.md#everyday-keys) [Try](./index.html) [Get](index.html#install) [More](../README.md)")
  build()
  expect(page()).toContain('<a href="#start">Start</a> <a href="#review--everyday-keys">Keys</a> <a href="#practice">Try</a> <a href="#install">Get</a> <a href="../README.md">More</a>')
})

test("shared installation topics and their subheadings stay visible on every platform", () => {
  append("docs/guide/install.md", "## Constructor\n### Example")
  build()
  expect(page()).toContain('id="install--first-install" data-topic="First install" data-os="fedora"')
  expect(page()).toContain('id="install--constructor" data-topic="Constructor">')
  expect(page()).toContain('id="install--example" data-topic="Example">')
})

const template = "scripts/guide-template.html"
const exercises = "scripts/guide-exercises.html"
for (const [file, input, reason] of [
  [template, "{{constructor}}", "Missing constructor"],
  [template, "{{__proto__}}", "Missing __proto__"],
  [template, '<a href="#missing">Jump</a><div data-id="missing"></div>', "Unknown link #missing"],
  [template, '<div id="practice"></div>', "Duplicate"],
  [exercises, '<!-- exercise --><div data-exercise="import--name-the-shoot"></div>', "Duplicate exercise"],
  [exercises, '<!-- exercise --><div data-exercise="import--missing"></div>', "Unknown exercise"],
  ["docs/guide/import.md", "```sh", "Unclosed code"],
]) {
  test(`reject ${reason} before overwriting a good guide`, () => {
    build()
    const good = page()
    append(file, input)
    expect(() => build()).toThrow(reason)
    expect(page()).toBe(good)
  })
}

test("--check catches a changed input without rewriting the page", () => {
  build()
  build("--check")
  const good = page()
  append("docs/guide/import.md", "New instructions")
  expect(() => build("--check")).toThrow("Rebuild")
  expect(page()).toBe(good)
})
