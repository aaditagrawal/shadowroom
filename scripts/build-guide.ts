#!/usr/bin/env bun
// Generate a plain, file://-safe guide from the same Markdown the app embeds.
// No JavaScript runtime or network is required to read the generated pages.
import { readFileSync, writeFileSync, readdirSync } from "node:fs"
import { resolve } from "node:path"

const root = resolve(import.meta.dir, "..")
const directory = resolve(root, "docs/guide")
const read = (file: string) => readFileSync(resolve(directory, file), "utf8")
const escape = Bun.escapeHTML
const chapters = [
  ["README", "First shoot"],
  ["install", "Installation"],
  ["import", "Import"],
  ["review", "Review and export"],
  ["duplicates", "Duplicates and Trash"],
  ["troubleshooting", "Troubleshooting"],
  ["updates", "What’s new"],
] as const
const filenames = chapters.map(([name]) => name + ".md")
const slug = (s: string) => s.toLowerCase().replace(/[^\p{L}\p{N}_ -]/gu, "").replaceAll(" ", "-")
const key = (name: string) => name === "README" ? "start" : name
const id = (name: string, fragment = "") => key(name) + (fragment ? "--" + fragment : "")

function destination(name: string, href: string): string {
  if (href === "index.html") return "#practice"
  if (href.startsWith("#")) return "#" + id(name, href.slice(1))
  const [file, hash] = href.split("#")
  if (filenames.includes(file)) return "#" + id(file.slice(0, -3), hash)
  return href
}

const naming = read("../../scripts/guide-exercises.html").trim()
const extras: Record<string, string> = Object.fromEntries(
  naming.split("<!-- exercise -->").map((part) => {
    const k = part.match(/data-exercise="([\w-]+)"/)?.[1]
    if (!k) throw new Error("Exercise must name its topic")
    return [k, part.trim()]
  })
)

function body(name: string, lines: string[]) {
  let text = lines.join("\n").trim()
  if (name === "README") {
    text = text.replace(/ On GitHub, start with the steps below.*in a browser\./, "")
  }
  return Bun.markdown.html(text).trim()
    .replace(/href="([^"]+)"/g, (_, href) => `href="${destination(name, href)}"`)
    .replace(/<p><img src="images\/([\w-]+)\.png" alt="([^"]*)" \/><\/p>/g,
      (_, stem, desc) => `<a class="shot" href="images/${stem}.png" data-shot="${stem}" aria-label="Enlarge screenshot. ${desc}"><img src="images/${stem}.png" width="1344" height="840" alt="${desc}" loading="lazy"><span aria-hidden="true">↗</span></a>`)
    .replace(/<table>([\s\S]+?)<\/table>/g, '<div class="table-wrap"><table>$1</table></div>')
}

type Topic = { name: string; title: string; anchor: string; level: number; lines: string[] }
const topics: Topic[] = []
const content: Record<string, string> = {}
const platform: Record<string, string> = {
  "fedora": "fedora",
  "other-linux-distributions": "linux",
  "macos": "mac",
}
const menus: string[] = []
for (const [name, title] of chapters) {
  const sections: Topic[] = []
  let code = false
  for (const line of read(name + ".md").split("\n")) {
    if (line.startsWith("\x60\x60\x60")) code = !code
    const h = !code && line.match(/^(#{1,3}) (.*)$/)
    if (h) {
      const anchor = id(name, slug(h[2]))
      if (topics.some((t) => t.anchor === anchor)) throw new Error("Duplicate " + anchor)
      const section = { name: title, title: h[2], anchor, level: h[1].length, lines: [] }
      topics.push(section)
      sections.push(section)
    } else if (line.startsWith("[") && (line.includes(" · ") || line.endsWith("→](review.md)"))) {
      // The chapter navigator already links these pages.
      continue
    } else if (sections.length > 0) {
      sections.at(-1)!.lines.push(line)
    }
  }
  if (code) throw new Error("Unclosed code in " + name)
  let os = ""
  const faq = name === "troubleshooting"
  const installation = name === "install"
  const html = sections.map((s) => {
    const heading = escape(s.title)
    const fragment = slug(s.title)
    const copy = body(name, s.lines)
    const extra = extras[s.anchor] || ""
    if (faq) {
      if (s.level === 1) return ""
      return `<details class="question" id="${s.anchor}" data-topic="${heading}"><summary>${heading}</summary><div class="answer">${copy}</div></details>`
    }
    if (installation && s.level <= 2) os = platform[fragment] || ""
    const rootTitle = s.level === 1 && name !== "updates"
    const tag = s.level === 3 ? "h4" : "h3"
    const head = rootTitle ? "" : `<${tag}>${heading}</${tag}>`
    if (!head && !copy && !extra) return ""
    return `<section id="${s.anchor}" data-topic="${heading}"${os ? ` data-os="${os}"` : ""}>${head}\n${copy}${extra ? "\n" + extra : ""}</section>`
  }).filter(Boolean).join("\n")
  if (faq || installation) {
    content[key(name)] = html
  } else {
    const links = sections.filter((s) => s.level > 1 && html.includes(`id="${s.anchor}"`))
      .map((s) => `<a href="#${s.anchor}">${escape(s.title)}</a>`).join("\n")
    menus.push(`<details class="chapter" id="${key(name)}">
<summary>${title}</summary>
<article><nav aria-label="${title} topics">${links}</nav>
${html}
<a href="#reference" class="return">Back to contents ↑</a></article>
</details>`)
  }
}

const frames = [
  "Snowy peaks above a green valley", "Lakeside cabin below a glacier",
  "Sunlight through a forest", "Boat on a turquoise lake",
  "Mountain above a meadow", "Layered ridges in the evening",
]
const samples = frames.map((alt, i) => `<button type="button" class="frame" data-image="${i}" aria-pressed="${i === 0}" aria-label="Frame ${2101+i}. ${alt}">
<span class="crop"><img src="images/import.png" width="1344" height="840" alt="${alt}" draggable="false"></span>
<span class="caption"><span>${2101+i}</span><span class="decision"></span><span class="stars"></span></span>
</button>`).join("\n")

// Rectangles are measured in the original 1344 × 840 captures. The outline
// lives in the optional viewer and is never added to the image itself.
const shots = [
  ["import", "Select a range", "Three frames are highlighted. All six are checked for copying. In Import, use Space to skip those three, or Esc to keep all six.", "import--check-or-skip-a-range", [228, 771, 279, 34]],
  ["verified", "Verify the copies", "Look for Verified, then choose Cull Imported Photos to review this shoot.", "import--copy-and-verify", [1122, 710, 212, 45]],
  ["catalog", "Find the keepers", "The bottom left of each photo shows its format. Select Picks to see the frames you’ve flagged.", "review--choose-the-frames-to-review", [5, 207, 213, 33]],
  ["review", "Check the detail", "Press Z over the detail you want to see at full size. Press P to keep the frame.", "review--check-focus-and-compare-near-misses", [228, 675, 94, 39]],
  ["export-picker", "Deliver your picks", "Select an empty folder outside the library. Check that the title says two picks, then choose Export to “Delivery”.", "review--export-the-photos", [809, 673, 186, 42]],
  ["deep-check", "Check a second card", "These six renamed photos match local copies. New now hides them. Use Uncheck to leave them out of All as well.", "import--check-a-card-for-duplicates-before-importing", [1169, 752, 166, 52]],
  ["deep-check-summary", "Read the counts", "Two library files moved. Four card photos still match and two need review. Choose View 2 skipped library paths or press V.", "import--what-are-skipped-library-paths", [675, 95, 240, 40]],
  ["skipped-paths", "Find a missing copy", "Use Copy Path to see where Shadowroom looked. When the files are accessible again, choose Check Again.", "import--what-are-skipped-library-paths", [1217, 181, 98, 41]],
  ["duplicates", "Compare copies", "A folder scan found eight photos in four sets. Mark a Pick to tell Shadowroom which copy to keep.", "duplicates--choose-which-copies-to-keep", [739, 47, 205, 39]],
  ["keep-one", "Review the extras", "Check the four proposed removals and the Trash destination. Press Esc if you’re unsure.", "duplicates--send-the-extras-to-trash", [373, 199, 597, 69]],
] as const
const gallery = shots.map(([file, title, desc, link, rect]) => `<li>
<a class="capture" data-shot="${file}" data-target="${rect.join(",")}" href="images/${file}.png" aria-label="Enlarge ${title.toLowerCase()}">
<img src="images/${file}.png" width="1344" height="840" loading="lazy" draggable="false" alt="${title} in Shadowroom"><span aria-hidden="true">↗</span></a>
<h3><a href="#${link}">${title}</a></h3><p>${desc}</p>
</li>`).join("\n")

const inputs = [
  "../../scripts/build-guide.ts", "../../scripts/guide-template.html",
  "../../scripts/guide-exercises.html", "../../packaging/shadowroom.svg",
  ...readdirSync(directory).filter((n) => n.endsWith(".md")).sort(),
]
const hash = new Bun.CryptoHasher("sha256")
for (const file of inputs) hash.update(read(file))
const partials: Record<string, string> = {
  ...content, samples, gallery, chapters: menus.join("\n"),
  digest: hash.digest("hex"),
  mark: read("../../packaging/shadowroom.svg").trim().replace("<svg ", '<svg aria-hidden="true" '),
  version: read("updates.md").split("\n")[0].replace("# Shadowroom ", ""),
}
const html = read("../../scripts/guide-template.html").replace(/\{\{(\w+)\}\}/g, (_, key) => {
  if (!(key in partials)) throw new Error("Missing " + key)
  return partials[key]
})
for (const [, anchor] of html.matchAll(/href="#([^"]+)"/g)) {
  if (!html.includes(`id="${anchor}"`)) throw new Error("Unknown link #" + anchor)
}
if (process.argv.includes("--check")) {
  if (read("index.html") !== html) throw new Error("Rebuild with bun scripts/build-guide.ts")
} else {
  writeFileSync(resolve(directory, "index.html"), html)
}
console.log(`Guide ready. ${topics.length} headings, ${shots.length} screenshots, ${frames.length} practice photos.`)
