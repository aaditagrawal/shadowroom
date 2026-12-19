// Pure guide rules shared by the Bun builder and the bounded checks.
export const chapters = [
  ["README", "First shoot"],
  ["install", "Installation"],
  ["import", "Import"],
  ["review", "Review and export"],
  ["duplicates", "Duplicates and Trash"],
  ["troubleshooting", "Troubleshooting"],
  ["updates", "What’s new"],
] as const
const filenames = chapters.map(([name]) => name + ".md")
export const slug = (s: string) => s.toLowerCase().replace(/[^\p{L}\p{N}_ -]/gu, "").replaceAll(" ", "-")
export const key = (name: string) => name === "README" ? "start" : name
export const id = (name: string, fragment = "") => key(name) + (fragment ? "--" + fragment : "")

export function destination(name: string, href: string): string {
  if (href.startsWith("#")) return "#" + id(name, href.slice(1))
  const [file, ...hash] = href.replace(/^(?:\.\/)+/, "").split("#")
  if (file === "index.html") return "#" + (hash.join("#") || "practice")
  if (filenames.includes(file)) return "#" + id(file.slice(0, -3), hash.join("#"))
  return href
}

export function scanLine(line: string, fence: string) {
  const marker = line.match(/^ {0,3}(`{3,}|~{3,})(.*)$/)
  if (fence) {
    // A shorter run or one followed by a language name is still example text.
    if (marker && marker[1].startsWith(fence) && !marker[2].trim()) fence = ""
  } else if (marker && (marker[1][0] === "~" || !marker[2].includes("`"))) {
    fence = marker[1]
  }
  if (fence) return { fence, heading: null, navigation: false }

  const heading = line.match(/^(#{1,3}) (.*)$/)
  const navigation = /^\[[^\]]+\]\([^)]+\)(?: · \[[^\]]+\]\([^)]+\))+$/.test(line)
    || /^\[[^\]]*→\]\(review\.md\)$/.test(line)
  return { fence, heading, navigation }
}

const platform: Record<string, string> = {
  "fedora": "fedora",
  "other-linux-distributions": "linux",
  "macos": "mac",
}

export function installTab(os: string, level: number, fragment: string) {
  if (level === 3) return os
  return Object.hasOwn(platform, fragment) ? platform[fragment] : ""
}

export function exercises(naming: string): Record<string, string> {
  const extras: Record<string, string> = Object.create(null)
  for (const part of naming.split("<!-- exercise -->")) {
    const topic = part.match(/\sdata-exercise="([\w-]+)"/)?.[1]
    if (!topic) throw new Error("Exercise must name its topic")
    if (extras[topic]) throw new Error("Duplicate exercise " + topic)
    extras[topic] = part.trim()
  }
  return extras
}

export function renderTemplate(template: string, partials: Record<string, string>, extras: Record<string, string>) {
  const html = template.replace(/\{\{(\w+)\}\}/g, (_, key) => {
    if (!Object.hasOwn(partials, key)) throw new Error("Missing " + key)
    return partials[key]
  })
  for (const [topic, exercise] of Object.entries(extras)) {
    if (!html.includes(exercise)) throw new Error("Unknown exercise topic " + topic)
  }
  const ids = new Set<string>()
  for (const [, anchor] of html.matchAll(/\sid="([^"]+)"/g)) {
    if (ids.has(anchor)) throw new Error("Duplicate id " + anchor)
    ids.add(anchor)
  }
  for (const [, anchor] of html.matchAll(/\shref="#([^"]+)"/g)) {
    if (!ids.has(anchor)) throw new Error("Unknown link #" + anchor)
  }
  return html
}
