// The links people use to navigate the illustrated guide.
import { expect, test } from "bun:test"
import { appendFileSync } from "node:fs"
import { join } from "node:path"
import { checkDocs, guideDigest } from "../check-docs"
import { folder } from "./folder"

test("reports a stale guide and broken offline links", async () => {
  const root = await folder({
    "README.md": "", "CONTRIBUTING.md": "", "THIRD_PARTY_NOTICES.md": "",
    "scripts/build-guide.ts": "", "scripts/guide-template.html": "", "scripts/guide-exercises.html": "",
    "packaging/shadowroom.svg": "", "docs/guide/import.md": "# Import",
  })
  const page = join(root, "docs/guide/index.html")
  await Bun.write(page, `<!-- Input SHA-256 ${guideDigest(root)} -->\n<a href="#import">Import</a><div id="import"></div>`)
  expect(checkDocs(root)).toEqual({ files: 5, errors: [] })
  await Bun.write(join(root, "docs/guide/import.md"), "# Copy")
  appendFileSync(page, '\n<a href="#removed">Broken</a>')
  expect(checkDocs(root).errors).toEqual([
    "Stale offline guide. Run bun scripts/build-guide.ts",
    "docs/guide/index.html:3: missing heading: #removed",
  ])
})

test("finds fragments in the current page and in another guide", async () => {
  const root = await folder({
    "THIRD_PARTY_NOTICES.md": "", "CONTRIBUTING.md": "",
    "README.md": "[Restore](docs/guide/cleanup.md#restore-1)",
    "docs/guide/cleanup.md":
      "[Jump](#2-choose-two-keepers)\n## 2. Choose two keepers\n### Restore\n### Restore\n[Missing](#not-a-heading)\n",
  })
  expect(checkDocs(root).errors).toEqual(["docs/guide/cleanup.md:5: missing heading: #not-a-heading"])
})

test("rejects missing, private and outside targets", async () => {
  const root = await folder({
    "THIRD_PARTY_NOTICES.md": "", "CONTRIBUTING.md": "",
    "README.md": "[a](gone.md)\n[b](.local/x.md)\n[c](../x.md)\n[web](https://example.com/x) [mail](mailto:a@b.c)",
  })
  expect(checkDocs(root).errors).toEqual([
    "README.md:1: missing target: gone.md",
    "README.md:2: private or external local target: .local/x.md",
    "README.md:3: private or external local target: ../x.md",
  ])
})
