// RPM provenance, license aggregation and rejection of unsafe metadata.
import { expect, test } from "bun:test"
import { join } from "node:path"
import { prepare } from "../rpm-prepare"
import { projectRoot } from "../lib"
import { folder } from "./folder"

async function fixture(changes: Record<string, unknown> = {}, license = "MIT/Apache-2.0") {
  const spec = "packaging/rpm/shadowroom.spec.in"
  const root = await folder({
    "source/Cargo.toml": '[package]\nname = "shadowroom"\nversion = "0.1.0"\n',
    "source/Cargo.lock": "version = 4\n",
    [`source/${spec}`]: await Bun.file(join(projectRoot, spec)).text(),
  })
  const output = join(root, "out")
  const version = await prepare({
    source: join(root, "source"), output, release: "2", sourceSha: "a".repeat(40), sourceEpoch: 1793059200,
    metadata: {
      resolve: { nodes: [{ id: "included" }] },
      packages: [
        { id: "included", name: "example", version: "1.2.3", license, rust_version: "1.93" },
        { id: "excluded", name: "unresolved", version: "9.0.0", license: "IGNORED" },
      ],
    },
    ...changes,
  })
  return { output, version }
}

test("records exact provenance and the resolved licenses", async () => {
  const { output, version } = await fixture()
  expect(version).toBe("0.1.0")
  const spec = await Bun.file(join(output, "shadowroom.spec")).text()
  for (const text of ["Release:        2%{?dist}", "rust >= 1.93.0", "(MIT OR Apache-2.0)", "(CC-BY-4.0)", "(OFL-1.1)"])
    expect(spec).toContain(text)
  expect(spec).toContain("* Tue Oct 27 2026")
  expect(spec).not.toContain("IGNORED")
  expect(spec).not.toContain("@SOURCE_SHA@")
  const provenance = await Bun.file(join(output, "SOURCE-PROVENANCE.json")).json()
  expect(provenance.source_commit).toBe("a".repeat(40))
  expect(provenance.cargo_lock_sha256).toHaveLength(64)
  expect(provenance.dependency_licenses.map((item: any) => item.name)).toEqual(["example"])
})

for (const license of ["MIT\n%build", "MIT %{lua:1}", "", "MIT @VERSION@"])
  test(`rejects the license ${JSON.stringify(license)}, which can change RPM macros`, () =>
    expect(fixture({}, license)).rejects.toThrow("license"))

for (const [change, message] of [
  [{ release: "0" }, "release must be"],
  [{ release: "1%{?dist}" }, "release must be"],
  [{ sourceSha: "HEAD" }, "source commit SHA"],
  [{ sourceEpoch: NaN }, "source commit time"],
] as const)
  test(`rejects ${JSON.stringify(change)}`, () => expect(fixture(change)).rejects.toThrow(message))
