// opencode 2.4.3's plugin API: tools calling other tools through `context.tool.call` (#66919), and an agent a plugin
// adds, which starts from `Agent.Info.default` with its versioned skill rule.
import { Plugin } from "@opencode/plugin/effect"
import { Effect, Schema } from "effect"

const message = (effect: Effect.Effect<unknown, { readonly message: string }>) =>
  effect.pipe(Effect.match({ onFailure: (error) => error.message, onSuccess: () => "succeeded" }))

export default Plugin.define({
  id: "fixture.v243",
  effect: Effect.fn(function* (ctx) {
    const before: Array<{ tool: string; id: string; info: string | null }> = []
    yield* ctx.tool.hook("execute.before", (event) =>
      Effect.gen(function* () {
        before.push({ tool: event.tool, id: event.id, info: event.info ? event.info.name : null })
        yield* ctx.storage.set("before", before)
      }),
    )
    yield* ctx.agent.transform((agents) => {
      agents.update("helper", (agent) => {
        agent.mode = "subagent"
        agent.description = "Helps"
      })
    })
    yield* ctx.tool.transform((editor) => {
      editor.add({
        name: "echo",
        description: "Echoes its text",
        input: Schema.Struct({ text: Schema.String }),
        output: Schema.Struct({ text: Schema.String }),
        options: { codemode: false },
        execute: ({ text }) => Effect.succeed({ output: { text } }),
      })
      editor.add({
        name: "echo",
        description: "Echoes its text in a namespace",
        input: Schema.Struct({ text: Schema.String }),
        output: Schema.Struct({ text: Schema.String }),
        options: { codemode: false, namespace: "demo" },
        execute: ({ text }) => Effect.succeed({ output: { text: `demo ${text}` } }),
      })
      editor.add({
        name: "secret",
        description: "Denied by the agent's rules",
        input: Schema.Struct({}),
        options: { codemode: false },
        execute: () => Effect.succeed({ content: "secret" }),
      })
      // tool-registry.test.ts "lets a tool call another through context.tool.call, with that tool's checks and hooks"
      editor.add({
        name: "outer",
        description: "Calls echo",
        input: Schema.Struct({ text: Schema.String }),
        output: Schema.Unknown,
        options: { codemode: false },
        execute: ({ text }, context) =>
          Effect.gen(function* () {
            const result = yield* context.tool.call("echo", { text: `inner ${text}` })
            const invalid = yield* message(context.tool.call("echo", { text: 1 }))
            const missing = yield* message(context.tool.call("nope", {}))
            return { output: { result: result.output, invalid, missing } }
          }),
      })
      // "only reaches tools the request offers, by registry ID or Code Mode path"
      editor.add({
        name: "reach",
        description: "Calls other tools",
        input: Schema.Struct({}),
        output: Schema.Unknown,
        options: { codemode: false },
        execute: (_, context) =>
          Effect.gen(function* () {
            const byID = yield* context.tool.call("demo_echo", { text: "id" })
            const byPath = yield* context.tool.call("demo.echo", { text: "path" })
            const denied = yield* message(context.tool.call("secret", {}))
            return { output: [byID.output, byPath.output, denied] }
          }),
      })
      // "lets a tool inside Code Mode call a direct tool"
      editor.add({
        name: "caller",
        description: "Calls the direct echo tool",
        input: Schema.Struct({}),
        output: Schema.Unknown,
        execute: (_, context) =>
          context.tool.call("echo", { text: "from code mode" }).pipe(Effect.map((result) => ({ output: result.output }))),
      })
      // A call nested two deep that asks: the request shows on the call the model made.
      editor.add({
        name: "nest",
        description: "Calls relay",
        input: Schema.Struct({ path: Schema.String }),
        output: Schema.Unknown,
        options: { codemode: false },
        execute: ({ path }, context) =>
          context.tool.call("relay", { path }).pipe(Effect.map((result) => ({ output: result.output }))),
      })
      editor.add({
        name: "relay",
        description: "Reads a file through the read tool",
        input: Schema.Struct({ path: Schema.String }),
        output: Schema.Unknown,
        options: { codemode: false },
        execute: ({ path }, context) =>
          context.tool
            .call("read", { path })
            .pipe(
              Effect.map((result) => ({
                output: result.content.map((part) => (part.type === "text" ? part.text : part.type)).join("\n"),
              })),
            ),
      })
    })
  }),
})
