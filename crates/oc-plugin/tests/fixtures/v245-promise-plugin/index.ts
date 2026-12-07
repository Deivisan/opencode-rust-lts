// opencode 2.4.5's Promise plugin API: the adapter gains session forms (#67863) and phone notifications with
// `push.send` hooks (#67460, #67461), the same host calls the Effect API makes.
import { Plugin } from "@opencode/plugin"
import { Schema } from "effect"

const message = (error: unknown) => (error instanceof Error ? error.message : String(error))

export default Plugin.define({
  id: "fixture.v245-promise",
  setup: async (ctx) => {
    const pushed: Array<unknown> = []
    await ctx.experimental.push.hook("send", async (event) => {
      pushed.push({ type: event.type, id: event.id, title: event.title, body: event.body, attention: event.attention })
      await ctx.storage.set("pushed", pushed)
      if (event.body === "drop") event.skip = true
      event.title = `promised ${event.title}`
      event.data = { ...event.data, promised: true }
    })
    await ctx.tool.transform((editor) => {
      editor.add({
        name: "notify",
        description: "Sends a phone notification",
        input: Schema.Struct({ body: Schema.String }),
        output: Schema.Unknown,
        options: { codemode: false },
        execute: async ({ body }, context) => {
          const push = ctx.experimental.push
          await push.send({ id: "note", sessionID: context.sessionID, body, attention: true })
          await push.send({ id: "dropped", sessionID: context.sessionID, body: "drop" })
          await push.clear(["dropped"])
          const missing = await push.send({ id: "x", sessionID: "ses_missing", body }).then(() => "sent", message)
          // The adapter decodes the session ID before the host sees it.
          const invalid = await push.send({ id: "y", sessionID: "not-a-session", body }).then(() => "sent", () => "refused")
          return { output: { missing, invalid } }
        },
      })
      editor.add({
        name: "forms",
        description: "Creates, reads and cancels a session form",
        input: Schema.Struct({}),
        output: Schema.Unknown,
        options: { codemode: false },
        execute: async (_, context) => {
          const form = ctx.session.form
          const created = await form.create({
            sessionID: context.sessionID,
            title: "Pick one",
            fields: [{ key: "choice", type: "string", title: "Choice", options: [{ label: "A", value: "a" }] }],
          } as never)
          const listed = await form.list({ sessionID: context.sessionID })
          const got = await form.get({ sessionID: context.sessionID, formID: created.id })
          await form.cancel({ sessionID: context.sessionID, formID: created.id, message: "not needed" })
          const after = await form.get({ sessionID: context.sessionID, formID: created.id })
          const foreign = await form
            .get({ sessionID: "ses_other", formID: created.id })
            .then(() => "found", () => "refused")
          return {
            output: {
              created: created.title,
              listed: listed.map((item) => item.id === created.id),
              state: (got as { state?: { status?: string } }).state?.status,
              after: (after as { state?: { status?: string } }).state?.status,
              foreign,
            },
          }
        },
      })
    })
  },
})
