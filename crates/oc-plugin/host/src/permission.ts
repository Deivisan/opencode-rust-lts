// What upstream's tool runtime takes from core's `Permission` (packages/core/src/permission.ts, 2.4.5).
//
// Since 2.4.5 `tool/runtime.ts` imports core's permission module to find a policy block or a user's correction that a
// tool's failure carries (`findSettlement`). That module also brings in core's config, machines, session store and
// database layer, none of which the helper runs, so build.ts resolves the import here instead. The classes are
// upstream's, with the same tags and fields. In the helper nothing raises them (permission requests and their
// declines are decided in Rust, see decline.ts), so the runtime's `instanceof` checks behave as with the real module.

import { Permission as PermissionSchema } from "@opencode/schema/permission"
import { Schema } from "effect"

export class CorrectedError extends Schema.TaggedError<CorrectedError>()("Permission.CorrectedError", {
  feedback: Schema.String,
}) {
  override get message() {
    return this.feedback
  }
}

export class BlockedError extends Schema.TaggedError<BlockedError>()("Permission.BlockedError", {
  rules: PermissionSchema.Ruleset,
  permission: Schema.String,
  resources: Schema.Array(Schema.String),
  reason: Schema.String.pipe(Schema.optional),
}) {
  override get message() {
    return this.reason ?? `Permission denied: ${this.permission}`
  }
}

export type Error = BlockedError | CorrectedError

export * as Permission from "./permission.js"
