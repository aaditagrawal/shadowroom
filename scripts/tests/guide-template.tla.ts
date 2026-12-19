import { exercises, renderTemplate } from "../guide.ts"

// Each action is one synchronous build of a small template. Keep the input in
// the trace even when several invalid builds have the same result.
let input = ""
let accepted = false
let valid = false

export function placeholder(key: "version" | "missing" | "constructor" | "__proto__") {
  if (input) return
  input = "{{" + key + "}}"
  valid = key === "version"
  try {
    const output = renderTemplate(input, { version: "1" }, {})
    if (valid && output !== "1") throw new Error("Wrong version")
    accepted = true
  } catch (e) {
    if (!(e instanceof Error && e.message.startsWith("Missing "))) throw e
  }
}

export function link(target: "missing" | "id" | "data-id" | "duplicate") {
  if (input) return
  const section = '<section id="x"></section>'
  input = '<a href="#x">jump</a>' + (target === "missing" ? "" : target === "data-id"
    ? '<section data-id="x"></section>' : target === "duplicate" ? section + section : section)
  valid = target === "id"
  try {
    renderTemplate(input, {}, {})
    accepted = true
  } catch (e) {
    if (!(e instanceof Error && /^(Unknown link|Duplicate )/.test(e.message))) throw e
  }
}

export function attach(second: "none" | "a" | "b" | "unknown") {
  if (input) return
  input = '<div data-exercise="a">first</div>'
  if (second !== "none") input += '<!-- exercise --><div data-exercise="' + second + '">second</div>'
  valid = second === "none" || second === "b"
  try {
    const extras = exercises(input)
    const chapters = (extras.a || "") + (extras.b || "")
    const output = renderTemplate("{{chapters}}", { chapters }, extras)
    if (valid && (!output.includes("first") || (second === "b" && !output.includes("second")))) {
      throw new Error("Lost exercise")
    }
    accepted = true
  } catch (e) {
    if (!(e instanceof Error && /^(Unknown exercise|Duplicate exercise)/.test(e.message))) throw e
  }
}

export const onlyValidBuilds = () => accepted === valid
