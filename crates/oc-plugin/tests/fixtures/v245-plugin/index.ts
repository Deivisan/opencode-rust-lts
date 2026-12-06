// opencode 2.4.5's plugin API: session forms (#67863), phone notifications with `push.send` hooks (#67460, #67461),
// and an `http.request` hook that answers a request itself (#67635).
import { Plugin } from "@opencode/plugin/effect"
import { Effect, Schema } from "effect"

const answer = [
  { id: "c", choices: [{ index: 0, delta: { role: "assistant", content: "answered by plugin" } }] },
  { id: "c", choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
]
  .map((chunk) => `data: ${JSON.stringify(chunk)}\n\n`)
  .join("")
  .concat("data: [DONE]\n\n")

export default Plugin.define({
  id: "fixture.v245",
  effect: Effect.fn(function* (ctx) {
    const pushed: Array<unknown> = []
    yield* (ctx as any).experimental.push.hook("send", (event: any) =>
      Effect.gen(function* () {
        pushed.push({ type: event.type, id: event.id, title: event.title, body: event.body, attention: event.attention })
        yield* ctx.storage.set("pushed", pushed)
        if (event.body === "drop") event.skip = true
        event.title = `hooked ${event.title}`
        event.data = { ...event.data, hooked: true }
        // Not the hook's to change: ignored.
        event.id = "changed"
      }),
    )
    yield* ctx.session.hook("http.request", (event: any) =>
      Effect.gen(function* () {
        const text = yield* Effect.promise(() => event.request.clone().text())
        if (!text.includes("answer locally")) return
        event.response = new Response(answer, { status: 200, headers: { "content-type": "text/event-stream" } })
      }),
    )
    yield* ctx.session.hook("http.response", (event: any) =>
      Effect.gen(function* () {
        const text = yield* Effect.promise(() => event.response.clone().text())
        if (text.includes("answered by plugin")) yield* ctx.storage.set("response", { status: event.response.status })
      }),
    )
    yield* ctx.tool.transform((editor) => {
      editor.add({
        name: "notify",
        description: "Sends a phone notification",
        input: Schema.Struct({ body: Schema.String, clear: Schema.optional(Schema.Boolean) }),
        output: Schema.Unknown,
        options: { codemode: false },
        execute: ({ body, clear }, context) =>
          Effect.gen(function* () {
            const push = (ctx as any).experimental.push
            yield* push.send({ id: "note", sessionID: context.sessionID, body, attention: true })
            if (clear) yield* push.clear(["note"])
            const missing = yield* push
              .send({ id: "x", sessionID: "ses_missing", body })
              .pipe(Effect.match({ onFailure: (error: any) => error.message, onSuccess: () => "sent" }))
            return { output: { missing } }
          }),
      })
      editor.add({
        name: "forms",
        description: "Creates, reads and cancels a session form",
        input: Schema.Struct({}),
        output: Schema.Unknown,
        options: { codemode: false },
        execute: (_, context) =>
          Effect.gen(function* () {
            const form = (ctx.session as any).form
            const created = yield* form.create({
              sessionID: context.sessionID,
              title: "Pick one",
              fields: [{ key: "choice", type: "string", title: "Choice", options: [{ label: "A", value: "a" }] }],
            })
            const listed = yield* form.list({ sessionID: context.sessionID })
            const got = yield* form.get({ sessionID: context.sessionID, formID: created.id })
            yield* form.cancel({ sessionID: context.sessionID, formID: created.id, message: "not needed" })
            const after = yield* form.get({ sessionID: context.sessionID, formID: created.id })
            const foreign = yield* form
              .get({ sessionID: "ses_other", formID: created.id })
              .pipe(Effect.match({ onFailure: () => "refused", onSuccess: () => "found" }))
            return {
              output: {
                created: created.title,
                listed: listed.map((item: any) => item.id === created.id),
                state: got.state?.status,
                after: after.state?.status,
                foreign,
              },
            }
          }),
      })
    })
  }),
})
