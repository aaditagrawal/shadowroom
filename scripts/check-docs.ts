#!/usr/bin/env bun
// Checks local links, heading fragments and references to private build evidence.
import { existsSync, readFileSync } from "node:fs"
import { dirname, extname, join, relative, resolve } from "node:path"
import { compare, projectRoot } from "./lib"

const glob = (directory: string, pattern: string) =>
  existsSync(directory)
    ? [...new Bun.Glob(pattern).scanSync({ cwd: directory })].map((name) => join(directory, name)).sort(compare)
    : []

/** GitHub-style anchors for the ATX headings and explicit IDs in our docs. */
function anchors(text: string) {
  const names = new Set([...text.matchAll(/<[^>]+\b(?:id|name)="([^"]+)"/g)].map((match) => match[1]))
  for (const [, title] of text.matchAll(/^#{1,6}[ \t]+(.+)$/gm)) {
    const plain = title.trim().replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    const base = plain.toLowerCase().replace(/[^\p{L}\p{M}\p{N}_ -]/gu, "").replaceAll(" ", "-")
    let key = base
    for (let count = 1; names.has(key); count++) key = `${base}-${count}`
    names.add(key)
  }
  return names
}

/** The same inputs as build-guide.ts. */
export function guideDigest(root: string) {
  const digest = new Bun.CryptoHasher("sha256")
  for (const path of [
    join(root, "scripts/build-guide.ts"),
    join(root, "scripts/guide-template.html"),
    join(root, "scripts/guide-exercises.html"),
    join(root, "packaging/shadowroom.svg"),
    ...glob(join(root, "docs/guide"), "*.md"),
  ])
    digest.update(readFileSync(path))
  return digest.digest("hex")
}

const decode = (text: string) => {
  try {
    return decodeURIComponent(text)
  } catch {
    return text
  }
}

export function checkDocs(root: string) {
  const files = ["README.md", "CONTRIBUTING.md", "THIRD_PARTY_NOTICES.md"].map((name) => join(root, name))
  files.push(...glob(join(root, "docs"), "**/*.md"))
  const errors: string[] = []
  const guide = join(root, "docs/guide/index.html")
  if (existsSync(guide)) {
    files.push(guide)
    if (!readFileSync(guide, "utf8").includes(`Input SHA-256 ${guideDigest(root)} -->`))
      errors.push("Stale offline guide. Run bun scripts/build-guide.ts")
  }
  const known = new Map<string, Set<string>>()
  const headings = (path: string) => {
    if (!known.has(path)) known.set(path, anchors(readFileSync(path, "utf8")))
    return known.get(path)!
  }
  for (const source of files) {
    const text = readFileSync(source, "utf8")
    for (const match of text.matchAll(/!?\[[^\]]*\]\(([^\s)]+)(?:\s+[^)]*)?\)|(?:src|href)="([^"]+)"/g)) {
      const url = (match[1] ?? match[2]).replace(/^[<>]+|[<>]+$/g, "")
      if (/^([a-z][a-z0-9+.-]*:|\/\/)/i.test(url)) continue
      const [, path, fragment = ""] = url.match(/^([^?#]*)(?:\?[^#]*)?(?:#(.*))?$/s)!
      const target = path ? resolve(dirname(source), decode(path)) : source
      const line = text.slice(0, match.index).split("\n").length
      const location = `${relative(root, source)}:${line}`
      const parts = relative(root, target).split("/")
      if (parts[0] === ".." || parts.some((part) => [".local", "target", "dist"].includes(part)))
        errors.push(`${location}: private or external local target: ${url}`)
      else if (!existsSync(target)) errors.push(`${location}: missing target: ${url}`)
      else if ([".md", ".html"].includes(extname(target)) && fragment && !headings(target).has(decode(fragment)))
        errors.push(`${location}: missing heading: ${url}`)
    }
  }
  return { files: files.length, errors }
}

if (import.meta.main) {
  const { files, errors } = checkDocs(projectRoot)
  for (const error of errors) console.error(error)
  console.log(`Checked ${files} documentation files, ${errors.length} errors`)
  process.exit(errors.length ? 1 : 0)
}
