import { scanLine } from "../guide.ts"

// Each step consumes one line after the chapter title. The reference grammar
// lists legal transitions for this alphabet independently of the parser's regex.
let fence = ""
let expectedFence = ""
let role = "body"
let expectedRole = "body"

type Line = "```" | "```sh" | "````" | "  ```" | "~~~" | "## Topic" | "text"
  | "[A](a) · [B](b)" | "[Next →](review.md)" | "[A](a) · explanation"

export function read(line: Line) {
  const next = scanLine(line, fence)
  fence = next.fence
  role = next.heading ? "heading" : next.navigation ? "skip" : "body"

  expectedRole = "body"
  if (expectedFence === "") {
    if (line === "```" || line === "```sh" || line === "  ```") expectedFence = "```"
    if (line === "````" || line === "~~~") expectedFence = line
    if (line === "## Topic") expectedRole = "heading"
    if (line === "[A](a) · [B](b)" || line === "[Next →](review.md)") expectedRole = "skip"
  } else if (line === expectedFence || (expectedFence === "```" && (line === "  ```" || line === "````"))) {
    expectedFence = ""
  }
}

export const matchingFence = () => fence === expectedFence
export const preserveContent = () => role === expectedRole
