// Regenerates assets/session-search/tools.json from an opencode checkout (with node_modules):
//   bun scripts/session-search-schemas.ts <opencode-checkout> assets/session-search/tools.json
// The session search tools' model-facing definitions come from core's own `definition` (tool/runtime.ts), so their
// JSON Schemas are exactly what the model receives (core/src/tool/plugin/session-search.ts, `sqlite_fts`).
const root = process.argv[2]
const out = process.argv[3]
const tools = await import(`${root}/packages/core/src/tool/plugin/session-search.ts`)
const { SessionSearch } = await import(`${root}/packages/core/src/session/search.ts`)
const runtime = await import(`${root}/packages/core/src/tool/runtime.ts`)

const definitions = [
  ["search", tools.SearchInput, SessionSearch.SearchOutput],
  ["read", tools.ReadInput, SessionSearch.ReadOutput],
].map(([name, input, output]) => {
  const definition = runtime.definition({
    name,
    description: "",
    input,
    output,
    options: { namespace: "opencode.session", codemode: { idempotent: true } },
  })
  return { name, inputSchema: definition.inputSchema, outputSchema: definition.outputSchema }
})
await Bun.write(out, JSON.stringify(definitions, null, 1) + "\n")
