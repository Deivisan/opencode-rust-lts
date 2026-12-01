// opencode 2.4.3's freeform `field`: a tool whose raw body is one string among other parameters. Models that take
// freeform tools write the others on a first `// @options:` line, which the AI package describes and parses.
import { Plugin } from "@opencode/plugin"
import { Schema } from "effect"

export default Plugin.define({
  id: "fixture.freeform-options",
  setup: async (ctx) => {
    await ctx.tool.transform((editor) => {
      editor.add({
        name: "run_script",
        description: "Run a script",
        input: Schema.Struct({
          script: Schema.String,
          timeout: Schema.optionalKey(Schema.Number.check(Schema.isInt())),
          background: Schema.optionalKey(Schema.Boolean),
        }),
        freeform: { type: "text", field: "script" },
        // A direct tool, so the model calls it itself rather than through Code Mode.
        options: { codemode: false },
        execute: async (input) => ({ content: JSON.stringify(input) }),
      })
    })
  },
})
