#!/usr/bin/env bun
// Scores GitHub Actions runs for docs/CI-PERFORMANCE.md: elapsed time, summed
// job time, the longest jobs, and exactly which tests ran. A faster run only
// counts when it lost no test: `--against` fails if any test of the baseline
// is missing from the same job and feature set.
//
//   bun scripts/ci-score.ts RUN_ID...
//   bun scripts/ci-score.ts RUN_ID --against BASELINE_RUN_ID [--json FILE]
import { $ } from "bun"
import { parseArgs } from "node:util"

type Step = { name: string; startedAt: string; completedAt: string; conclusion: string }
type Job = Step & { steps: Step[] }
type Run = {
  databaseId: number; attempt: number; url: string; headSha: string
  conclusion: string; createdAt: string; jobs: Job[]
}

const seconds = (from: string, to: string) => Math.max(0, (Date.parse(to) - Date.parse(from)) / 1000)

export function summarize(run: Run) {
  // Skipped jobs report no usable times. Publishing waits on other services.
  const jobs = run.jobs
    .filter((job) => job.conclusion !== "skipped" && Date.parse(job.completedAt) > 0)
    .map((job) => ({
      name: job.name,
      conclusion: job.conclusion,
      seconds: seconds(job.startedAt, job.completedAt),
      steps: job.steps
        .filter((step) => step.conclusion !== "skipped")
        .map((step) => ({ name: step.name, seconds: seconds(step.startedAt, step.completedAt) })),
      startedAt: job.startedAt,
      completedAt: job.completedAt,
    }))
  const starts = jobs.map((job) => Date.parse(job.startedAt))
  const ends = jobs.map((job) => Date.parse(job.completedAt))
  return {
    run_id: run.databaseId,
    attempt: run.attempt,
    url: run.url,
    head_sha: run.headSha,
    conclusion: run.conclusion,
    // From the first job, so that waiting for a free runner does not count.
    elapsed_seconds: jobs.length ? (Math.max(...ends) - Math.min(...starts)) / 1000 : 0,
    summed_job_seconds: jobs.reduce((sum, job) => sum + job.seconds, 0),
    jobs: jobs.map(({ startedAt, completedAt, ...job }) => job),
  }
}

/** Every test in a `gh run view --log` export, as `job | features | binary | name`. */
export function testsIn(log: string) {
  const ran = new Set<string>()
  const ignored = new Set<string>()
  let job = "", features = "", binary = ""
  for (const line of log.split("\n")) {
    const [name, , ...rest] = line.split("\t")
    if (!rest.length) continue
    if (name !== job) [job, features, binary] = [name, "", ""]
    // Drop the timestamp and colors.
    const text = rest.join("\t").replace(/^\S+ /, "").replace(/\x1b\[[0-9;]*m/g, "")
    const command = text.match(/^##\[group\]Run (cargo .*)/)?.[1]
    if (command) features = command.match(/--features[ =](\S+)/)?.[1] ?? ""
    const running = text.match(/^\s*Running (?:unittests )?(\S+) \(/)?.[1]
    if (running) binary = running
    const test = text.match(/^test (\S+)(?: - should panic)? \.\.\. (ok|ignored|FAILED)/)
    if (test) (test[2] === "ignored" ? ignored : ran).add([job, features, binary, test[1]].join(" | "))
  }
  return { ran, ignored }
}

async function load(id: string) {
  const fields = "attempt,databaseId,url,headSha,status,conclusion,createdAt,jobs"
  const run = await $`gh run view ${id} --json ${fields}`.json()
  if (run.status !== "completed") throw new Error(`Run ${id} is still active`)
  const log = await $`gh run view ${id} --log`.text()
  return { ...summarize(run), tests: testsIn(log) }
}

const clock = (value: number) => `${Math.floor(value / 60)}m${String(Math.round(value % 60)).padStart(2, "0")}s`

if (import.meta.main) {
  const { values, positionals } = parseArgs({
    args: process.argv.slice(2),
    allowPositionals: true,
    options: { against: { type: "string" }, json: { type: "string" } },
  })
  if (!positionals.length) throw new Error("Usage: bun scripts/ci-score.ts RUN_ID... [--against RUN_ID] [--json FILE]")
  const baseline = values.against ? await load(values.against) : undefined
  const runs = []
  for (const id of positionals) runs.push(await load(id))
  for (const run of [...(baseline ? [baseline] : []), ...runs]) {
    console.log(`\n${run.run_id} ${run.conclusion}: elapsed ${clock(run.elapsed_seconds)}, all jobs ${clock(run.summed_job_seconds)}, ${run.tests.ran.size} tests ran, ${run.tests.ignored.size} ignored`)
    for (const job of run.jobs.toSorted((a, b) => b.seconds - a.seconds)) {
      const slow = job.steps.filter((step) => step.seconds >= 10).map((step) => `${step.name} ${step.seconds}s`)
      console.log(`  ${clock(job.seconds).padStart(7)}  ${job.name}${slow.length ? `: ${slow.join(", ")}` : ""}`)
    }
  }
  let lost = 0
  if (baseline) {
    for (const run of runs) {
      const missing = [...baseline.tests.ran].filter((test) => !run.tests.ran.has(test))
      lost += missing.length
      console.log(`\n${run.run_id} lost ${missing.length} and added ${[...run.tests.ran].filter((test) => !baseline.tests.ran.has(test)).length} tests`)
      for (const test of missing.slice(0, 40)) console.log(`  lost ${test}`)
    }
  }
  if (values.json) {
    const all = [...(baseline ? [baseline] : []), ...runs]
    await Bun.write(values.json, JSON.stringify({
      schema: 2,
      method: "Job and step times from gh run view. Tests counted from the logs, per job and feature set.",
      runs: all.map(({ tests, ...run }) => ({ ...run, tests_ran: tests.ran.size, tests_ignored: tests.ignored.size })),
    }, null, 2) + "\n")
  }
  if (lost) process.exit(1)
}
