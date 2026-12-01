// opencode 2.4.3's Promise plugin API: an API call with an aborted signal rejects before it starts (#65980), and an
// automation with an invalid target is refused (core/test/plugin/automation.test.ts).
import { Plugin } from "@opencode/plugin"

export default Plugin.define({
  id: "fixture.v243-promise",
  setup: async (ctx) => {
    await ctx.command.transform((editor) => {
      editor.add({
        name: "abort",
        description: "Delete an automation with an aborted signal",
        execute: async (input) => {
          const created = await ctx.experimental.automation.create({
            directory: ctx.location.directory,
            name: "kept inbox",
            trigger: { type: "cron", cron: "0 9 * * *" },
            action: { type: "prompt", prompt: "Check the balance now.", to: { session: input.sessionID } },
          })
          const controller = new AbortController()
          controller.abort()
          const rejected = await ctx.experimental.automation
            .delete({ automationID: created.id }, { signal: controller.signal })
            .then(
              () => null,
              (error: unknown) => (error as { name?: string } | undefined)?.name ?? String(error),
            )
          const invalid = await ctx.experimental.automation
            .create({
              sessionID: input.sessionID,
              name: "empty target",
              trigger: { type: "every", every: "1 hour" },
              action: { type: "prompt", prompt: "Check in.", to: {} as never },
            })
            .then(
              () => null,
              (error: unknown) => (error instanceof Error ? error.message : String(error)),
            )
          const bySession = await ctx.experimental.automation.create({
            sessionID: input.sessionID,
            directory: undefined,
            name: "session inbox",
            trigger: { type: "cron", cron: "0 * * * *", tz: "Europe/Madrid" },
            action: { type: "prompt", prompt: "Clean up the inboxes now.", to: { session: input.sessionID } },
          })
          const listed = await ctx.experimental.automation.list({ directory: ctx.location.directory })
          await ctx.storage.set("abort", {
            created: created.id,
            rejected,
            invalid,
            bySession: { name: bySession.name, directory: bySession.directory ?? null },
            listed: listed.map((item) => item.name),
          })
        },
      })
    })
  },
})
