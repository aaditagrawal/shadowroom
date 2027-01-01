import { expect, test } from "bun:test"
import { summarize, testsIn } from "../ci-score"

test("names each test by job, features and binary", () => {
  const line = (job: string, text: string) => `${job}\tstep\t2026-01-01T00:00:00.0000000Z ${text}`
  const log = [
    line("Core", "##[group]Run cargo test --locked --no-default-features --features a,b"),
    line("Core", "\x1b[1m\x1b[32m     Running\x1b[0m unittests src/lib.rs (target/debug/deps/x-1)"),
    line("Core", "test one ... ok"),
    line("Core", "test two ... ignored, needs a camera"),
    line("Core", "##[group]Run cargo test --locked"),
    line("Core", "     Running tests/api.rs (target/debug/deps/api-1)"),
    line("Core", "test one ... ok"),
    line("Other", "test three - should panic ... ok"),
  ].join("\n")
  const { ran, ignored } = testsIn(log)
  expect([...ran]).toEqual(["Core | a,b | src/lib.rs | one", "Core |  | tests/api.rs | one", "Other |  |  | three"])
  expect([...ignored]).toEqual(["Core | a,b | src/lib.rs | two"])
})

test("measures from the first job and leaves out skipped ones", () => {
  const job = (name: string, conclusion: string, startedAt: string, completedAt: string) =>
    ({ name, conclusion, startedAt, completedAt, steps: [] })
  const run = summarize({
    databaseId: 1, attempt: 1, url: "", headSha: "", conclusion: "success", createdAt: "2026-01-01T00:00:00Z",
    jobs: [
      job("a", "success", "2026-01-01T00:01:00Z", "2026-01-01T00:02:00Z"),
      job("b", "success", "2026-01-01T00:01:30Z", "2026-01-01T00:04:00Z"),
      job("c", "skipped", "2026-01-01T00:09:00Z", "2026-01-01T00:09:00Z"),
    ],
  })
  expect([run.elapsed_seconds, run.summed_job_seconds, run.jobs.length]).toEqual([180, 210, 2])
})
