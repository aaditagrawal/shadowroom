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
  if (href === "index.html") return "#practice"
  if (href.startsWith("#")) return "#" + id(name, href.slice(1))
  const [file, hash] = href.split("#")
  if (filenames.includes(file)) return "#" + id(file.slice(0, -3), hash)
  return href
}

export function scanLine(line: string, fence: string) {
  if (line.startsWith("```")) fence = fence ? "" : "```"
  const heading = !fence && line.match(/^(#{1,3}) (.*)$/)
  const navigation = line.startsWith("[") && (line.includes(" · ") || line.endsWith("→](review.md)"))
  return { fence, heading, navigation }
}

const platform: Record<string, string> = {
  "fedora": "fedora",
  "other-linux-distributions": "linux",
  "macos": "mac",
}

export function installTab(os: string, level: number, fragment: string) {
  return level <= 2 ? platform[fragment] || "" : os
}

export function exercises(naming: string): Record<string, string> {
  return Object.fromEntries(
    naming.split("<!-- exercise -->").map((part) => {
      const k = part.match(/data-exercise="([\w-]+)"/)?.[1]
      if (!k) throw new Error("Exercise must name its topic")
      return [k, part.trim()]
    })
  )
}

export function renderTemplate(template: string, partials: Record<string, string>, extras: Record<string, string>) {
  const html = template.replace(/\{\{(\w+)\}\}/g, (_, key) => {
    if (!(key in partials)) throw new Error("Missing " + key)
    return partials[key]
  })
  for (const [, anchor] of html.matchAll(/href="#([^"]+)"/g)) {
    if (!html.includes(`id="${anchor}"`)) throw new Error("Unknown link #" + anchor)
  }
  return html
}
