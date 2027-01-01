// ELF requirements parsing and package boundaries.
import { expect, test } from "bun:test"
import { symlinkSync } from "node:fs"
import { join } from "node:path"
import { audit, compareVersions, inspect, requiredVersions, type Inspection } from "../check-linux-abi"
import { folder } from "./folder"

test("readelf runs in a fixed locale whatever the caller's is", async () => {
  const root = await folder({ readelf: '#!/bin/sh\necho " (SONAME) name: [$LC_ALL]"\n' })
  await Bun.$`chmod +x ${join(root, "readelf")}`
  const before = process.env.LC_ALL
  process.env.LC_ALL = "fr_FR.UTF-8"
  try {
    expect(inspect("example", join(root, "readelf")).soname).toBe("C")
  } finally {
    if (before === undefined) delete process.env.LC_ALL
    else process.env.LC_ALL = before
  }
})

test("definitions and symbol binding are not runtime requirements", () => {
  expect(requiredVersions(`Version definition section '.gnu.version_d' contains 1 entry:
  0x001c: Name: GLIBC_2.44 Flags: none Version: 3
Version needs section '.gnu.version_r' contains 1 entry:
  0x0000: Version: 1 File: libc.so.6 Cnt: 2
  0x0010: Name: GLIBC_2.17 Flags: none Version: 2
  0x0020: Name: GLIBC_2.39 Flags: WEAK Version: 3
`)).toEqual([
    { library: "libc.so.6", name: "GLIBC_2.17", weak: false },
    { library: "libc.so.6", name: "GLIBC_2.39", weak: true },
  ])
})

test("versions compare as numbers", () => {
  expect(compareVersions("2.28", "2.9")).toBeGreaterThan(0)
  expect(compareVersions("2.28", "2.28.1")).toBeLessThan(0)
  expect(() => compareVersions("2.28junk", "2.28")).toThrow()
})

test("scans libraries once and keeps mandatory version records", async () => {
  const root = await folder({ "libcodec.so.1": "\x7fELFtest", launcher: "#!/bin/sh\n" })
  symlinkSync("libcodec.so.1", join(root, "libcodec.so"))
  let calls = 0
  const record: Inspection = {
    requires: [{ library: "libc.so.6", name: "GLIBC_2.34", weak: false }],
    needed_libraries: ["libc.so.6"], search_paths: ["$ORIGIN"], soname: "libcodec.so.1",
  }
  const result = audit(root, "2.28", "readelf", ["libcodec.so.1"], () => (calls++, record))
  expect(calls).toBe(1)
  expect(result.result).toBe("FAIL")
  expect(result.errors).toEqual(["libcodec.so.1: requires GLIBC_2.34 from libc.so.6 (maximum 2.28)"])
  expect(result.objects[0]).toMatchObject({ external_libraries: ["libc.so.6"], minimum_glibc: "2.34" })
})

test("a missing payload and links out of the package fail", async () => {
  const root = await folder({ "package/readme": "", outside: "\x7fELFtest" })
  symlinkSync(join(root, "outside"), join(root, "package/liboutside.so"))
  const { result, errors } = audit(join(root, "package"), "2.28", "readelf", ["libheif.so.1"])
  expect(result).toBe("FAIL")
  expect(errors).toEqual([
    "Package file escapes root: liboutside.so",
    "No ELF objects found in package",
    "Required bundled library missing: libheif.so.1",
  ])
})
