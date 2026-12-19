import { destination } from "../guide.ts"

let target = ""
let expected = ""

type Chapter = "README" | "install" | "import" | "review" | "duplicates" | "troubleshooting" | "updates"

export function chapter(name: Chapter, prefix: "" | "./", fragment: "" | "#topic") {
  if (expected) return
  target = destination("review", prefix + name + ".md" + fragment)
  expected = (name === "README" ? "#start" : "#" + name) + (fragment ? "--topic" : "")
}

export function local(name: Chapter) {
  if (expected) return
  target = destination(name, "#topic")
  expected = name === "README" ? "#start--topic" : "#" + name + "--topic"
}

export function other(href: "index.html" | "./index.html" | "index.html#install" | "../README.md" | "https://example.org/#top") {
  if (expected) return
  target = destination("README", href)
  expected = href === "index.html#install" ? "#install" : href.endsWith("index.html") ? "#practice" : href
}

export const correctDestination = () => target === expected
