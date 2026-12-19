import { installTab, slug } from "../guide.ts"

let tab = ""
let expected = ""

export function heading(level: 1 | 2 | 3, title: "Fedora" | "Other Linux distributions" | "macOS" | "First launch" | "Constructor") {
  tab = String(installTab(tab, level, slug(title)))
  if (level !== 3) {
    expected = title === "Fedora" ? "fedora" : title === "Other Linux distributions" ? "linux" : title === "macOS" ? "mac" : ""
  }
}

export const reachableTab = () => tab === expected
