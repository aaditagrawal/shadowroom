// Every lockfile stays in sync with the released path dependency.
import { expect, test } from "bun:test"
import { validateLockfiles } from "../release-metadata"
import { folder } from "./folder"

const check = async (root: string, prototype: string) => {
  const lock = (version: string) => `[[package]]\nname = "shadowroom"\nversion = "${version}"\n`
  await validateLockfiles(
    await folder({ "Cargo.lock": lock(root), "tools/compat-desktop/Cargo.lock": lock(prototype) }), "0.1.6")
}

test("accepts matching lockfiles", () => check("0.1.6", "0.1.6"))
test("names a stale prototype lockfile", () =>
  expect(check("0.1.6", "0.1.4")).rejects.toThrow("tools/compat-desktop/Cargo.lock"))
test("names a stale root lockfile", () => expect(check("0.1.5", "0.1.6")).rejects.toThrow(/^Cargo\.lock/))
