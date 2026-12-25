#!/usr/bin/env bun
// Builds or runs Shadowroom with a pinned, optional linker on Linux x86_64.
//   bun scripts/dev-link.ts [--runner cargo|mbx] [--profile NAME]
//     [--linker wild|mold] setup|build|run [cargo arguments...] [-- app arguments...]
import { $ } from "bun"
import {
  accessSync, constants, existsSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, readlinkSync,
  realpathSync, renameSync, rmSync, statSync, symlinkSync,
} from "node:fs"
import { homedir } from "node:os"
import { dirname, isAbsolute, join, resolve } from "node:path"
import { projectRoot, sha256 } from "./lib"

const linkers = {
  wild: {
    directory: "wild-linker-0.11.0-x86_64-unknown-linux-gnu",
    executable: "wild",
    url: "https://github.com/wild-linker/wild/releases/download/0.11.0/wild-linker-0.11.0-x86_64-unknown-linux-gnu.tar.gz",
    sha256: "25012a78de164686f552b7703b5d0223adab4829c79cd1fb351108221d61c7d8",
  },
  mold: {
    directory: "mold-3.0.0-x86_64-linux",
    executable: "bin/mold",
    url: "https://github.com/rui314/mold/releases/download/v3.0.0/mold-3.0.0-x86_64-linux.tar.gz",
    sha256: "6c90d4a474c7c0409dfb575be03a5345878ac14fdba18de8b40fa58c60121189",
  },
}
type Name = keyof typeof linkers

const home = (path: string) => path.replace(/^~(?=\/|$)/, homedir())
const toolsRoot = () =>
  resolve(home(process.env.SHADOWROOM_BUILD_TOOLS ||
    join(process.env.XDG_DATA_HOME || "~/.local/share", "shadowroom-build/tools")))

function requireExecutable(path: string) {
  try {
    if (!statSync(path).isFile()) throw 0
    accessSync(path, constants.X_OK)
  } catch {
    throw new Error(`Missing executable: ${path}`)
  }
}

/** `ld-bin/ld` is what `-B` makes the compiler find instead of the system linker. */
function addAdapter(directory: string, { executable }: { executable: string }) {
  requireExecutable(join(directory, executable))
  mkdirSync(join(directory, "ld-bin"), { recursive: true })
  const adapter = join(directory, "ld-bin/ld")
  const target = join("..", executable)
  const existing = lstatSync(adapter, { throwIfNoEntry: false })
  if (!existing) symlinkSync(target, adapter)
  else if (!existing.isSymbolicLink()) throw new Error(`Refusing to replace an existing file: ${adapter}`)
  else if (readlinkSync(adapter) !== target)
    throw new Error(`Existing linker adapter has an unexpected target: ${adapter}`)
}

async function setup(name: Name, root: string) {
  const linker = linkers[name]
  const directory = join(root, linker.directory)
  mkdirSync(root, { recursive: true })
  if (existsSync(directory)) {
    addAdapter(directory, linker)
    console.error(`Using existing ${name}: ${directory}`)
    return
  }
  const staging = mkdtempSync(join(root, `.${name}-`))
  try {
    const archive = join(staging, "linker.tar.gz")
    await $`curl -fsSL --retry 2 --proto =https --proto-redir =https --output ${archive} ${linker.url}`
    if ((await sha256(archive)) !== linker.sha256)
      throw new Error(`SHA-256 mismatch for ${name}; refusing to install it.`)
    const extracted = join(staging, "extracted")
    mkdirSync(extracted)
    // The checksum pins these exact bytes. tar itself refuses paths outside.
    await $`tar -xzf ${archive} -C ${extracted} --no-same-owner --no-same-permissions`
    const contents = readdirSync(extracted, { withFileTypes: true })
    if (contents.length !== 1 || contents[0].name !== linker.directory || !contents[0].isDirectory())
      throw new Error(`Unexpected top-level directory in the ${name} archive.`)
    addAdapter(join(extracted, linker.directory), linker)
    try {
      renameSync(join(extracted, linker.directory), directory)
    } catch (error) {
      // Another setup finished first, with the same pinned bytes.
      if (!existsSync(directory)) throw error
      addAdapter(directory, linker)
    }
  } finally {
    rmSync(staging, { recursive: true, force: true })
  }
  console.error(`Installed ${name}: ${directory}`)
}

function linkerAdapter(name: Name, root: string) {
  const { directory, executable } = linkers[name]
  const adapter = join(root, directory, "ld-bin/ld")
  try {
    requireExecutable(join(root, directory, executable))
    requireExecutable(adapter)
    if (realpathSync(adapter) !== realpathSync(join(root, directory, executable)))
      throw new Error(`Unexpected linker adapter: ${adapter}`)
  } catch (error) {
    throw new Error(`${(error as Error).message}\nRun: bun scripts/dev-link.ts --linker ${name} setup`)
  }
  return adapter
}

/** Compiles the desktop app and returns the status and executable. */
async function build(runner: string, profile: string, adapter: string, args: string[]) {
  const child = Bun.spawn(
    [
      join(projectRoot, "scripts/check-linux-local.sh"), "--runner", runner, "rustc", "--locked",
      "--profile", profile, "--bin", "shadowroom", "--message-format=json-render-diagnostics", ...args,
      "--", "-C", "linker-features=-lld", "-C", `link-arg=-B${dirname(adapter)}/`,
    ],
    { cwd: projectRoot, stdin: "inherit", stdout: "pipe", stderr: "inherit" },
  )
  let executable: string | undefined
  const handle = (line: string) => {
    let event: any
    try {
      event = JSON.parse(line)
    } catch {}
    if (event === null || typeof event !== "object") return process.stderr.write(line + "\n")
    if (event.reason === "compiler-message" && event.message?.rendered) process.stderr.write(event.message.rendered)
    if (event.reason === "compiler-artifact" && event.executable && event.target?.name === "shadowroom" &&
        event.target.kind?.includes("bin"))
      executable = event.executable
  }
  let rest = ""
  const decoder = new TextDecoder()
  for await (const chunk of child.stdout) {
    const lines = (rest + decoder.decode(chunk, { stream: true })).split("\n")
    rest = lines.pop()!
    lines.forEach(handle)
  }
  if (rest) handle(rest)
  const status = await child.exited
  if (executable && !isAbsolute(executable)) executable = join(projectRoot, executable)
  return { status, executable }
}

async function main(args: string[]) {
  const usage = (message: string): never => {
    console.error(`dev-link: ${message}`)
    process.exit(2)
  }
  if (process.platform !== "linux" || process.arch !== "x64")
    usage("Optional local linkers are supported only on Linux x86_64.")
  const options: Record<string, string> = { "--runner": "cargo", "--profile": "dev-fast", "--linker": "wild" }
  while (args[0] in options) {
    if (args.length < 2) usage(`${args[0]} requires a value.`)
    options[args[0]] = args[1]
    args = args.slice(2)
  }
  const [task, ...rest] = args
  const { "--runner": runner, "--profile": profile, "--linker": name } = options
  if (!["cargo", "mbx"].includes(runner)) usage("--runner requires cargo or mbx.")
  if (!profile || profile.startsWith("-")) usage("--profile requires a Cargo profile name.")
  if (!Object.hasOwn(linkers, name)) usage("--linker requires wild or mold.")
  if (task === "setup") {
    if (rest.length) usage("setup takes no Cargo or application arguments.")
    await setup(name as Name, toolsRoot())
    return 0
  }
  if (task !== "build" && task !== "run") usage("Choose setup, build or run.")
  const boundary = task === "run" ? rest.indexOf("--") : -1
  const cargo = boundary < 0 ? rest : rest.slice(0, boundary)
  const application = boundary < 0 ? [] : rest.slice(boundary + 1)
  const { status, executable } = await build(runner, profile, linkerAdapter(name as Name, toolsRoot()), cargo)
  if (status) return status
  if (!executable) throw new Error("The build succeeded without reporting the Shadowroom executable.")
  requireExecutable(executable)
  if (task === "build") return 0
  const app = Bun.spawn([executable, ...application], { stdin: "inherit", stdout: "inherit", stderr: "inherit" })
  // Let the app finish its own shutdown.
  for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"] as const) process.on(signal, () => app.kill(signal))
  return app.exited
}

if (import.meta.main) {
  try {
    process.exit(await main(process.argv.slice(2)))
  } catch (error) {
    console.error(`dev-link: ${(error as Error).message}`)
    process.exit(1)
  }
}
