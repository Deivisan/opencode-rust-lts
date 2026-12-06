// Re-runs the programs of a recording through an upstream 2.4.5 Code Mode package and rewrites their results (each
// `gap` note is kept). Run from anywhere with the package's dependencies installed:
//
//   TZ=UTC bun run cases-2.4.5.ts <opencode>/packages/codemode crates/oc-codemode/tests/fixtures/psychoscript-0.11.0.json
//
// psychoscript-0.11.0-binary.json and psychoscript-0.11.0-limits.json are recorded the same way.
//
// Every program runs in one runtime, which tests/common/language.rs rebuilds (`runtime_2_4_5`): the tools `echo`
// (returns its input), `shop.show` (returns nothing) and `fail` (refuses with a ToolError), and the extension `host`,
// whose `echo` returns its arguments, `echoAsync` does the same asynchronously, `reject` rejects with a host
// TypeError, `bytes` returns a host Buffer of "host", and `open` throws a host Error with a cause.
const [pkg, file] = process.argv.slice(2)
const { CodeMode, Extension, Tool, toolError } = await import(`${pkg}/src/index.ts`)
const { Effect } = await import(Bun.resolveSync("effect", `${pkg}/src`))
const echo = Tool.make({ description: "Echo the input", input: {}, output: {}, execute: (input: unknown) => Effect.succeed(input) })
const show = Tool.make({ description: "Show raw input", input: { type: "object" }, execute: () => Effect.succeed("ok") })
const fail = Tool.make({ description: "Fail", input: {}, execute: () => Effect.fail(toolError("refused")) })
const host = Extension.make({
  name: "host",
  globals: {
    echo: (...args: Array<unknown>) => args,
    echoAsync: async (...args: Array<unknown>) => args,
    reject: async () => {
      throw new TypeError("nope")
    },
    bytes: () => Buffer.from("host"),
    open: () => {
      const cause = Object.assign(new Error("ENOENT: no such file or directory, open 'x'"), {
        code: "ENOENT",
        errno: -2,
        path: "x",
        detail: { retried: true },
      })
      throw new Error("open failed", { cause })
    },
  },
})
const runtime = CodeMode.make({ tools: { echo, shop: { show }, fail }, extensions: [host], limits: { timeoutMs: 5000 } })
const cases: Array<{ code: string; result: unknown; gap?: string }> = await Bun.file(file).json()
let changed = 0
for (const item of cases) {
  // Normalize the way the Rust side compares: a round trip through JSON text.
  const result = JSON.parse(JSON.stringify(await Effect.runPromise(runtime.execute(item.code))))
  if (JSON.stringify(result) !== JSON.stringify(item.result)) changed++
  item.result = result
}
// One case per line: deeply nested results would otherwise take a line per level.
await Bun.write(file, "[\n" + cases.map((item) => JSON.stringify(item)).join(",\n") + "\n]\n")
console.log(`${cases.length} cases, ${changed} results changed`)
