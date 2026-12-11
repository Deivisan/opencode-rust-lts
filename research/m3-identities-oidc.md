# M3 — Identities OIDC (2.5.1): superfície, riscos no HOST e plano de porte

> **Natureza:** relatório de análise para decisão. Nenhum código foi alterado.
> **Fontes:** mainline `anomalyco/opencode` @ `v2.5.1` (clone em `~/.cache/tmp/opencode/up-2.5.1`),
> este fork @ `rodin/m3-analysis`. Plano vigente: `docs/UPGRADE-2.5.1.md` (M3 = L, "revisão de
> segurança dedicada antes de integrar").
> **Commits:** `7dd7f48be` / PR #68709 (feat, 46 arquivos, +2774/−143, OpenAPI +107) ·
> `97d74beb6` / PR #69406 (fix, token só no header que referencia) · `278c16f01` / #68347 (LiteLLM,
> consumidor adjacente — já portado como P4, ramo identity adiado para cá).
> Entre `v2.4.6..v2.5.1` só esses dois commits tocam os arquivos de identity; o "consumo em MCP OAuth"
> está **dentro** do `7dd7f48` (`mcp/index.ts`, `mcp/oauth.ts: identityProvider`), não há um commit `6d…` separado.

---

## 1. Superfície (o que o upstream 2.5.1 implementa)

Spec normativa: `specs/v2/identities.md` (197 linhas, status **Draft**, "partly implemented behind
the `identities` flag"). Implementação: `packages/core/src/identity.ts` (342 linhas) +
`packages/core/src/identity/oidc.ts` (248) + schemas em `packages/schema/src/config/identity.ts` (50).
Testes upstream: `packages/core/test/identity.test.ts` (549, 15 casos) +
`packages/core/test/mcp/identity.test.ts` (270, 7 casos) + fixture IdP fake (`test/fixture/oidc.ts`).

### 1.1 O que é uma identity

Uma **identity é um mapa nomeado de topo de config**, não um campo solto de provider:

```jsonc
{
  "identities": {
    "acme":  { "type": "oidc",    "name": "Acme SSO", "issuer": "https://acme.okta.com/...",
               "client_id": "0oa…", "scope": "openid profile offline_access ai.use" },
    "vault": { "type": "command", "name": "Vault",    "command": ["vault", "token"] }
  },
  "providers": { "acme-ai": { "identity": "acme", "settings": { "baseURL": "…" } } },
  "mcp": { "servers": { "jira": { "type": "remote", "url": "…", "identity": "acme" } } }
}
```

- `Config.Info.identities: Record<string, Config.Identity.Info>` (union tagged por `type`);
  `Config.Provider.identity: string?` e `Mcp.RemoteConfig.identity: string?` são **apenas o nome**
  (`Config.Identity.Token = "access" | "id"` escolhe qual token enviar).
- O caso de uso: gateway corporativo (LiteLLM, Kong, Portkey, proxy interno) valida um token do IdP
  da empresa (Okta, Entra ID, Keycloak, Google). IT entrega a config (managed config ou
  `/.well-known/opencode`); a pessoa faz login uma vez em `/connect` e **todos** os providers/MCPs
  que nomeiam a identity passam a funcionar. Um sign-in só, credencial única.
- **Não implementado upstream** (spec §Implementation Status): forma por-consumidor
  `{ id, scope }` (audiências Entra distintas), device authorization grant, `{identity:<id>}` em
  headers de **MCP server**, retry de request após 401 com token renovado, token exchange (RFC 8693),
  e rastreio de origem da config (ver §2). São perguntas abertas da spec — não portar.

### 1.2 `Identity` no grafo de serviços (o "node")

`Identity.node` é um **location node** Effect (`makeLocationNode`, deps: `Config`, `Flag`,
`Credential`, `AppProcess`, `httpFetch`). Interface pública com 3 operações:

| Operação | Contrato |
|---|---|
| `get(id)` | A identity configurada, ou `undefined` se inexistente **ou se a flag `identities` estiver off** |
| `token(id)` | Token corrente, renovando se vencendo (30 s de antecedência, `REFRESH_AHEAD`) |
| `headers(headers)` | Substitui cada `{identity:<id>}` pelo token **daquele request**; com flag off devolve cópia literal |

Erros tipados: `Identity.NotFound` ("isn't defined"), `Identity.SignInRequired`
("Sign in to \<name\> in /connect", com `reason` opcional), `Identity.Token` ("Could not get a token…").

Credencial: **uma por identity**, no store global sob `integrationID = "identity:<id>"` (namespace
próprio — uma identity chamada `openai` nunca toca a credencial do provider `openai`), com
`methodID = "oidc"`. O sign-in é oferecido **por cada provider/MCP que usa a identity**, como método
OAuth `"Sign in with <name>"` **primeiro** da lista (`identity:<id>`), mas persiste uma vez só:
re-login substitui (nunca acumula contas), label = claims do ID token (`email`/`preferred_username`/`name`
+ `· <identity name>`, decodificados **sem verificar assinatura** — só para exibição e para o `exp`).

### 1.3 `oidc`: discovery, PKCE, loopback, refresh

`identity/oidc.ts` reutiliza a infra de OAuth do MCP (`@modelcontextprotocol/client`:
`startAuthorization`/`exchangeAuthorization`/`refreshAuthorization` + `McpOAuth.discoverMetadata`):

- **Discovery** do `issuer` (`/.well-known/openid-configuration`, com fallback RFC 8414 via
  `discoverMetadata`); sem metadata → erro nomeando a identity.
- **Authorization code + PKCE (S256)**, `state` de 32 bytes, listener loopback (o mesmo
  `OauthLoopback.listenLoopback` do MCP). `redirect_uri` customizado é validado estritamente:
  só `http://`, host `127.0.0.1|localhost`, porta explícita, coerente com `callback_port`
  (1–65535). Caso especial Google: `access_type=offline` quando falta (refresh token).
- **Fallback paste**: o redirect colado manualmente completa via `OauthRedirect.submit`
  (essencial quando browser e servidor estão em máquinas distintas — SSH/container e, no nosso HOST,
  browser no PC × servidor no phone).
- **`client_secret`**: aceito para IdPs que exigem (mesmo regime do `oauth.client_secret` do MCP);
  spec diz "not recommended", PKCE público preferido. Vai ao endpoint de token junto do `client_id`.
- **Refresh**: com `scope` da config (Entra recusa refresh sem scope); recusa explícita
  (`invalid_grant`/`invalid_client`/`unauthorized_client`) → `RefreshRejected` → a credencial é
  **invalidada no lugar** (access/refresh zerados, `expires: 0`, `metadata.rejected: true`), continua
  selecionada, aparece como `needs_auth` ("The sign-in expired") e **não tenta refresh de novo**
  até um sign-in novo substituir. Qualquer outro erro é transitório e não invalida.
- **Vida útil sem `expires_in`**: `exp` do JWT (não verificado — só agendamento) → token opaco com
  refresh renova a cada 1 h → opaco sem refresh: `expires: 0`, enviado até o gateway recusar.
  `token: "id"`: após refresh sem ID token novo, o anterior é reutilizado **só enquanto não expirado**;
  expirado → `SignInRequired`. O `expires` persistido é `min(access, id)` quando `token: "id"`.
- **Binding anti-troca**: `owns()` exige `methodID == "oidc"` **e** `metadata.issuer` (normalizado
  sem barras finais) == issuer da config **e** `metadata.client_id` == cliente da config. Credencial
  de outra definição da mesma identity: nunca enviada, refresh nunca usado, conta como signed-out
  ("The saved sign-in is for a different identity provider"). O refresh re-checa `owns()` antes de
  qualquer chamada — refresh token nunca vai para outro issuer/cliente.

### 1.4 `command` (`Config.Identity.CommandEncoded`): programa local → token

```jsonc
{ "type": "command", "name": "Vault", "command": ["vault", "token", "--audience", "ai-gateway"] }
```

- Executa **na máquina do servidor**, sem shell (`ChildProcess.make(program, args)`), com
  `extendEnv: true` (herda **todo** o env do processo), `stdin: ignore`, timeout 60 s, saída ≤ 1 MiB.
- Saída: token "bare" (trim) ou JSON `{ token, expires_at? }` (ISO 8601 ou Unix s).
  Sem `expires_at`: cache de 5 min. Renovação dentro de 30 s da expiração. Cache chaveado por
  `JSON.stringify(command)` + lock por identity. Exit ≠ 0 → erro só com o status (stdout/stderr
  **nunca** logados — comentário no código: "Its output can hold secrets, so only the status is reported").
- **Sem sign-in**: não aparece em `/connect`, não tem credencial. É executado sob demanda, a cada
  request que precisa do token (amortizado pelo cache).

### 1.5 Injeção em headers e token routing (`#69406`)

- `{env:…}`/`{file:…}` são resolvidos **no load** da config. `{identity:<id>}` é resolvido **a cada
  request** (`Identity.headers`), então token renovado entra sem reload.
- Provider **sem** header de referência: token vai em `Authorization: Bearer <t>` (substituindo
  qualquer `Authorization` configurado) e **substitui** qualquer chave configurada — para pacotes
  AI SDK, `settings.apiKey` vira o placeholder `opencode-identity-bearer` (`AISDK.IDENTITY_KEY`),
  removido no transport (`aisdk.ts: identityBearer` limpa query params e headers que contenham o
  placeholder, injeta o `Authorization` corrente de um mapa `bearers` atualizado a cada `language()`),
  `false` nos demais. Provider com identity **não tem integração própria**: método de chave ignorado.
- **Fix #69406** (`97d74beb6`, essencial — portar junto, nunca o estado pré-fix): se os headers do
  modelo selecionado referenciam **a identity nomeada** (`Identity.referenced(headers).has(named)`),
  o token vai **só** naquele header (ex.: `x-portkey-api-key: {identity:acme}`) e **não** há
  `Authorization` bearer duplicado. Antes do fix, o token vazava em dois headers para gateways/logs.
- MCP remoto com identity: substitui o OAuth próprio do servidor (`identityProvider` em
  `mcp/oauth.ts`: `token()` pede o corrente a cada request; `onUnauthorized` lança
  `UnauthorizedError` com a mensagem de sign-in → `needs_auth`). Servidor com identity **nunca é
  pooled** entre locations e **não guarda listing de tools** entre restarts (o mesmo nome de identity
  pode ser outra conta em outro location). `SignInRequired` vira `needs_auth`; `NotFound` vira erro
  genérico (`failed`) — assimetria upstream a reproduzir ou documentar.
- **Identity que some/undefined**: fail-closed. Provider/MCP que nomeia identity inexistente falha
  com "isn't defined" e **nunca** faz fallback para outra credencial; sem token válido, provider
  reporta "Sign in to … in /connect" em vez de deixar o gateway responder 401. Com a **flag off**,
  a identity é ignorada por completo: provider volta ao método próprio (chave), MCP volta ao OAuth
  próprio, e `{identity:…}` permanece **literal** no header (o gateway é quem devolve 401).

### 1.6 Flag

`identities` entra no registry de flags (não opt-in-only, não local-only): **on em builds
local/dev, off em release** salvo `experimental.identities: true` ou `OPENCODE_FLAGS=identities|all`.
Sem rota HTTP nova — é config + resolução de token. No wire 2.5.1 (já no nosso `assets/openapi.json`
via G1): `Config.Identity.OidcEncoded`, `Config.Identity.CommandEncoded`, `Config.Identity.Token`,
`Config.InfoEncoded.identities`, `experimental.identities`, `Config.ProviderEncoded.identity`,
`Provider.Info.experimental.identity`, `Connection.CredentialInfo.experimental.identity`,
`Mcp.RemoteConfigEncoded.identity`.

---

## 2. Riscos de segurança para o nosso HOST

Contexto HOST (`docs/HOST.md`): **um** `serve --service` no phone serve todos os clientes
(TUI, WebUI, app Android, OpenBot, ACP); credencial de provider mora no serviço (§2.4);
escuta em loopback+LAN+USB+VPN (§2.3), HTTP puro sem TLS (§5/G5), senha de pareamento com
sessão de 30 dias (G11); **o env do processo do service não é scrubado** (G4 confirmado —
sidecars herdam env, plugin host bun roda sem `env_clear`). É nesse desenho que as peças acima pousam.

### 2.1 `CommandEncoded` — execução de programa local disparada por request (risco crítico)

- **Superfície nova de exec no servidor, sem prompt.** Hoje, executar programa a partir de config
  já existe (formatter, LSP, MCP local, plugins), mas esses caminhos disparam por ação local
  (edit, connect explícito, permissão de tool). O token de identity é buscado **automaticamente**
  a cada request de modelo/MCP — qualquer cliente autenticado do HOST (TUI, WebUI, um link
  `pair --remote` vazado = 30 dias de agente, G11) vira gatilho de execução no phone, sem passar
  pelo sistema de permissões de tool.
- **`extendEnv: true` × G4.** O programa herda o env integral do processo do service — justamente
  o env que o review G4 já flagrou como não-scrubado (variáveis de `service set env`, e qualquer
  segredo que o dono coloque no ambiente do serviço). Um programa malicioso lê env/arquivos e
  exfiltra pela rede; o upstream só protege o *output* (não loga stdout/stderr), não o *processo*.
- **Origem não rastreada (lacuna admitida upstream).** A spec (§Implementation Status) diz
  explicitamente: *"Tracking where an identity's config came from, so a repository or `.well-known`
  config can't point it at another destination or add a token command… is handled separately."*
  Ou seja, no upstream 2.5.1 uma **config de projeto** (`.opencode/` de um repo clonado) ou de
  **well-known remoto** pode definir `type: command` e um provider que a nomeia — e o token
  (`az account get-access-token`, Vault etc.) é buscado pela máquina do servidor quando um cliente
  usa aquele provider. No modelo de entrega que a própria spec promove (IT manda via well-known),
  isso é "config remota executa programa local" por desenho.
- **Observação honesta:** o fork já executa comandos vindos de config (formatter sem `env_clear`
  em `oc-tools/src/formatter.rs`, `credential_process` da AWS, MCP local). A diferença incremental
  do `CommandEncoded` é o trio *disparo automático por qualquer cliente remoto + env integral +
  origem remota possível*. Sem gate de origem, ele é estritamente pior que os precedentes.

### 2.2 `client_secret` em config

- Segredo de cliente OIDC em texto puro dentro de `opencode.json` (global/ projeto/ well-known),
  e **`config.get` o devolve** a qualquer cliente autenticado do HOST (nosso `config_get` em
  `oc-backend` serializa as entries sem redact — só o CLI `debug config` usa
  `oc_config::redact::redact_config`, que cobre `client_secret` pelo regex de nomes `secret`).
  No desenho HOST, "cliente autenticado" inclui sessão pareada de 30 dias de qualquer máquina do dono.
- Mesmo regime do `oauth.client_secret` de MCP, que **já** portamos e aceitamos (`oc-config`
  `McpOAuth.client_secret`). O risco é conhecido e pré-existente; identities só ampliam o número
  de lugares onde mora um segredo em config. Mitigação barata: manter a config global com permissão
  do dono (já é o caso dos dirs XDG) e **não** incentivar `client_secret` (preferir cliente público
  + PKCE, como a spec recomenda).

### 2.3 Vazamento de token (headers, logs, cross-provider)

- **Token routing (#69406) é o controle principal** e precisa do teste de vazamento junto:
  token só no header que referencia; sem `Authorization` duplicado; para pacotes AI SDK, o
  placeholder nunca sai (`identityBearer` limpa URL/headers). Sem o fix, todo gateway que usa
  header customizado recebe o bearer também — duplicação em logs de gateway/proxy.
- **Nuance não coberta pelo fix:** `Identity.headers()` resolve `{identity:<qualquer>}` presente
  nos headers, mesmo que o provider nomeie **outra** identity em `identity`. Um provider que nomeia
  `acme` mas tem header `{identity:vault}` envia os **dois** tokens para o `baseURL` de `acme`.
  Cross-provider leakage por config — no nosso porte, restringir o preenchimento à identity nomeada
  pelo provider é um hardening de poucas linhas que o upstream não fez.
- **Logs:** upstream loga apenas `identity sign-in completed/failed` (com `message` do IdP) e
  `identity sign-in expired`; nosso stack (`oc-ai`) não loga headers de request em nenhum caminho
  encontrado, e `redact_config` cobre nomes `*secret*|*token|authorization|cookie|credential`.
  O que **não** pode regredir: erro de command/refresh nunca incluir stdout/stderr/corpo — o
  precedente ruim a não copiar é o `credential_process` da AWS (`chain.rs` inclui stderr na mensagem).
- **Labels:** o label da conexão vem de claims não verificados do ID token — é exibição, não decisão.
  Mas `email`/`preferred_username` de um IdP malicioso viram texto na UI de todos os clientes; tratar
  como dado não-confiável (o upstream já faz, é só label).

### 2.4 Revogação, expiração e "identity sumiu"

- **Sign-out local ≠ revogação no IdP.** O `Identity.signIn` upstream **não** define `revoke`:
  remover a conexão só apaga a credencial local. Refresh token copiado continua válido no IdP até
  expirar/revogar lá. Para o dono (conta pessoal), aceitável e igual ao comportamento de outros
  OAuth nossos sem `revoke`; mas deve estar escrito no relatório de aceite, não ser surpresa.
- **Refresh recusado** invalida no lugar e para de tentar (bom: sem martelar o IdP, sem loop).
  **Token opaco sem refresh** (`expires: 0`) vive até o gateway recusar → 401 do gateway, e sem
  retry-com-renewal (não implementado upstream) o request simplesmente falha.
- **Credencial órfã por troca de definição:** trocar `issuer`/`client_id` ou redefinir a identity
  torna a credencial salva inutilizável por construção (`owns()`) — comportamento correto e
  fail-closed, mas o usuário vê "sign in again" sem a config ter mudado de forma visível. Documentar.
- **AI SDK placeholder:** o mapa `bearers` por modelo cacheado é o ponto frágil upstream (token
  renovado precisa reentrar no mapa a cada `language()`). No nosso twin isso muda de forma:
  resolvemos modelo por request (ver §3), então o bearer entra fresco em cada resolve — **verificar**
  em teste de sessão longa que o cache de modelo não congela token vencido.

### 2.5 Loopback callback no HOST

- O listener de callback OIDC sobe **no phone** (127.0.0.1 do servidor). Browser no PC redireciona
  para `127.0.0.1` do PC → não alcança o phone sem túnel (SSH/USB-NCM) — o fallback **paste do
  redirect** é o caminho real no HOST, e precisa funcionar (já existe em `oc-ai` credentials:
  `redirect::submit`/`pasted`, usado por LiteLLM/GitLab). `callback_port` fixo em serviço
  compartilhado: um sign-in por vez (o global é único por desenho), colisão com outro processo na
  porta é erro nomeado, não silencioso — aceitável.

---

## 3. Mapa de twins Rust (onde cada peça entra, o que já existe)

Estado atual verificado nesta worktree: **o wire já existe, o comportamento não.**
`crates/oc-server/src/generated.rs` tem `ConfigIdentityOidcEncoded`, `ConfigIdentityCommandEncoded`,
`ConfigIdentityToken`, `ConfigInfoEncoded.identities`, `ConfigProviderEncoded.identity`,
`ProviderInfo.experimental.identity`, `ConnectionCredentialInfo.experimental.identity`,
`McpRemoteConfigEncoded.identity`, `experimental.identities` (tudo do regen G1).
Mas `crates/oc-config` **não** decodifica nada disso (`Info` sem `identities`, `Provider` sem
`identity`, `McpRemote` sem `identity`, flag `identities` fora do `REGISTRY` em `flag.rs`,
`Experimental` sem o campo) — hoje a chave é silenciosamente descartada no decode, e
`config.get` **perde** os campos na ida. `oc-core/src/litellm.rs` (linhas 16–18, 183–184) e
`oc-ai/src/catalog/litellm.rs` / `credentials/flows/litellm.rs` já marcam o encaixe como "M3".

| Peça upstream | Twin Rust | Estado / trabalho |
|---|---|---|
| `schema/config/identity.ts` (Oidc/Command/Token) | `oc-config/src/schema.rs`: enum `Identity { Oidc{…}, Command{…} }`, `Info.identities`, `Provider.identity`, `Experimental.identities` | Novo. Decode espelha `McpOAuth` (mesmos campos); `command` só entra se a opção "portar inteiro" vencer (§5) |
| `config/normalize.ts` (`decodeMap` de identities) | `oc-config/src/normalize.rs` (padrão `decode_map` já usado por providers) | Novo, pequeno. Invariante de preserve: chaves desconhecidas geram diagnóstico, não derrubam o load |
| `config/flag.ts` (registry `identities`) | `oc-config/src/flag.rs` `REGISTRY` + `Experimental::flag()` | Novo, trivial. Fora de `OPT_IN_ONLY`/`LOCAL_ONLY` → default off no canal release, como upstream |
| `fold::configured_providers` / `Identity.providers()` | `oc-config/src/fold.rs` (já itera providers por documento) | estender: mapa provider→identity por documento, último documento vence |
| `Identity` service (`token`/`headers`/`referenced`/`owns`/`expiry`/`bearer`/`invalidated`) | **`oc-core/src/identity.rs` novo** (paralelo a `models.rs`/`mcp.rs`), dono do refresh-ahead, do binding `owns()` e do fill de headers por request | Novo. É o coração do batch. Store via `DbCredentials` (`oc-core/src/models.rs`, já global por `integration_id`) |
| `identity/oidc.ts` (authorize/refresh) | **`oc-ai` flow novo** (`credentials/flows/oidc.rs` ou em `identity` do oc-config?) — montagem sobre `credentials::{callback,pkce,redirect,page}` **já portados** (LiteLLM SSO é o template) + discovery `oc-mcp::oauth::discovery::discover_metadata` (**já existe**) | Novo sobre primitivas existentes; refresh com binding issuer/client espelha `oc-mcp/oauth/refresh.rs` (que já recusa outro issuer) |
| `Integration.OAuthImplementation.identity` (sign-in compartilhado: credencial em outro `integrationID`, status `needs_auth`, label por claims, 1 conta só, método `first`) | `oc-ai/src/credentials/integration.rs`: trait `OAuthMethod` **não tem** o conceito — `integration_id()` conflaciona "quem oferece" com "onde persiste" (`settle()` persiste em `input.integration_id`) | **Peça mais invasiva.** Adicionar campo opcional tipo `identity: { storage_id, name, status }` ao trait + resolução em `get/list/active/resolve/remove_connection` (hoje: lista só credenciais do próprio integration, resolve via `implementation(cred.integration_id, method)`) |
| `ConfigIdentityPlugin` / `ConfigProviderPlugin` (método primeiro, provider sem integração própria, `experimental.identity`) | `oc-core/src/integrations.rs` (`register`/`register_oauth`/`register_litellm` são o lugar; `Environment` ganha as identities configuradas) + `oc-ai/src/catalog/types.rs` `ProviderInfo` (**sem campo `experimental` hoje** — adicionar `experimental.identity`) | Novo. Provider só-identity não pode ganhar método `key` (upstream suprime): nosso `register` roda por catálogo, precisa do conjunto de providers-com-identity como entrada |
| `model-resolver.ts` (bearer × header referenciado, strip de `apiKey`, placeholder AI SDK) | `oc-core/src/models.rs` `resolve_selected`/`resolve_model` → `oc-ai/src/catalog/resolve.rs` (headers já viram `settings.headers`; credentials já omitem `apiKey/authToken/accessToken` quando há credential) | Adaptar: com identity nomeada, **não** resolver a connection própria; token fresco por resolve; regra #69406; placeholder só onde o pacote AI SDK exige chave (nosso bridge `oc-core/src/aisdk.rs` — verificar se o placeholder é sequer necessário no twin Rust) |
| MCP: `identityProvider`, `credentialsOf`, sem pool/sem listing salvo/reconnect por `identity:<id>` | `oc-mcp`: `config.rs` `RemoteConfig.identity` (serde, após `oauth`); `oauth/connect.rs` nova variante `ConnectAuth::identity(source)` com `token()`/`on_unauthorized()` sobre um trait **injetado pelo oc-core** (oc-mcp não pode depender de oc-core — mesmo padrão do `AuthProvider`/`McpCredentialStore`); `manager.rs` seleção/reconnect/pool/saved; `oc-core/src/mcp.rs` `register_integrations` registra o método compartilhado no `mcp_<hash>` | Novo nos dois crates; o trait fronteira é a decisão de desenho do batch |
| LiteLLM ramo identity (`litellm.ts` requestAuth/inputs/header fill) | `oc-core/src/litellm.rs::request_api_key`/`inputs`/`load` (lacuna marcada nas linhas 16–18) + `oc-ai/catalog/litellm.rs` | Novo, contido: token da identity entra como `apiKey` de discovery/chat quando o provider `litellm` nomeia identity; fingerprint `identity:<id>` em vez do segredo (upstream faz exatamente isso) |
| UI app/tui (esconder rename/add, texto de sign-out compartilhado) | `oc-tui/src/app/integration.rs` (diálogo de integração; hoje não lê `experimental.identity`); WebUI vem do rebuild T3 (pin 2.5.1) | Pequeno na TUI; WebUI **não** bloqueia o núcleo (método OAuth genérico funciona na UI antiga, só faltam os textos de sign-out compartilhado) |
| `oc-server` handlers | **nenhum novo** — `generated.rs` já tem os tipos; falta o `conv` produzir `experimental.identity` (`oc-backend`, via `ProviderInfo`/`ConnectionInfo` novos acima) e `config.get` round-tripar depois que `oc-config` decodificar | Pequeno, depende dos dois itens acima |

O que **já existe e barateia** (verificado): credential store global com lock de refresh por
credencial e flock interoperável (`Integrations::refresh_locked`), PKCE/loopback/paste/page
(`oc-ai/src/credentials/{pkce,callback,redirect,page}.rs`), discovery OIDC/RFC8414
(`oc-mcp/src/oauth/discovery.rs`), refresh com recusa de outro issuer (`oc-mcp/oauth/refresh.rs`),
status `needs_auth` por conexão (`oc-ai` `ConnectionStatus` + `oc-mcp` `Status::needs_auth`),
redact de config por nome de chave (`oc-config/src/redact.rs`), policies `provider.use` /
`integration.connect` / `mcp.use` (`oc-config/src/policy.rs` — a spec sugere usá-las para travar
uso a um provider só; funcionam sem mudança), e o precedente de spawn com `env_clear`
(`oc-tools/src/shell/service.rs`, `oc-core/src/claude_agent/process.rs`) para um eventual command saneado.

---

## 4. Plano de batches e critérios de aceite de segurança

Ordem proposta (cada etapa fecha gate `test-rodin` sozinha; flag `identities` segue **off no
release** até a última etapa liberar):

| # | Batch | Conteúdo | Crates |
|---|---|---|---|
| M3.1 | **Schema sem comportamento** | `Identity` (só `oidc` na opção recomendada) em `oc-config` + normalize + `Info.identities`/`Provider.identity`/`McpRemote.identity` + flag `identities` no registry/experimental; `config.get` round-trips; `ProviderInfo.experimental.identity` e `ConnectionInfo.experimental` fluem para o wire com valor `None` estrutural | oc-config, oc-ai (tipos), oc-mcp (config serde), oc-backend (conv) |
| M3.2 | **OIDC flow + sign-in compartilhado** | flow `authorize`/`refresh` (discovery, PKCE, loopback, paste, binding `owns`) em oc-ai sobre as primitivas existentes; suporte a sign-in compartilhado no `OAuthMethod` (persistir em `identity:<id>`, método primeiro, 1 credencial, status de rejeitada/mismatched, label por claims); registro do método por provider em `integrations.rs` | oc-ai, oc-core |
| M3.3 | **Identity service + resolução de provider** | `oc-core/src/identity.rs` (token com refresh-ahead sob lock, `owns`, `invalidated`, fill `{identity:}` restrito à nomeada, JWT `exp`); fiação em `resolve_selected` com a regra #69406 (só no header que referencia; sem bearer duplicado; chave configurada ignorada; fail-closed sem fallback); ramo identity do LiteLLM (`litellm.rs`) | oc-core, oc-ai (resolve) |
| M3.4 | **Consumo MCP** | `RemoteConfig.identity` de ponta a ponta: trait de fonte de token injetado pelo oc-core, `ConnectAuth` variante identity, `credentialsOf`, sem pool, sem listing salvo, reconnect ao trocar a credencial `identity:<id>`, reconciliação ao ligar/desligar a flag; server sem token → `needs_auth` com a mensagem da identity | oc-mcp, oc-core |
| M3.5 | **UI mínima** | TUI: esconder rename/add-account para conexão compartilhada e texto de sign-out ("sai de tudo"); WebUI fica para o rebuild T3 | oc-tui |

`CommandEncoded`, se um dia entrar, é batch **M3.6 separado** com gate próprio (§5) — nunca junto.

### Critérios de aceite de segurança (bloqueantes antes de ligar a flag por default no release)

1. **Routing:** teste com gateway fake que captura headers (espelho do teste #69406 upstream):
   com `{identity:<id>}` no header customizado, `Authorization`/query/`x-api-key` **ausentes**;
   sem header de referência, só `Authorization: Bearer`; placeholder AI SDK nunca aparece no fio.
2. **Cross-identity:** header `{identity:outra}` **não** é preenchido quando o provider nomeia outra
   identity (hardening nosso sobre o upstream); identity indefinida → erro nomeado, zero fallback
   para chave configurada, zero token de outra identity no request.
3. **Binding:** credencial com issuer/`client_id` divergente nunca é enviada nem tem o refresh
   usado (espelho do teste upstream "uses only a credential issued by…", inclusive via
   `connection.resolve` genérico); refresh recusado invalida no lugar, não repete a chamada, e a
   conexão mostra `needs_auth`; re-sign-in substitui mantendo 1 credencial.
4. **Redaction/logs:** `client_secret` some no `debug config` (teste em `oc-config/redact`);
   nenhum token (access/id/refresh), stdout/stderr de command ou corpo de erro de token endpoint
   aparece em log/evento/erro de API — grep de regressão nos caminhos novos.
5. **Env:** nenhum spawn novo herda o env do service sem `env_clear` + lista curada (vale já para o
   M3.6 futuro); o processo do service continua sem segredos desnecessários no env (respeitar G4:
   nada de segredo via `service set env`).
6. **Policy:** `provider.use` deny remove o provider mesmo com identity válida; `integration.connect`
   deny impede o sign-in; sign-in de identity **não** concede uso de provider negado.
7. **Flag off = comportamento 2.4.6:** provider volta à chave própria, MCP volta ao OAuth próprio,
   `{identity:}` literal não quebra o load (só falha no gateway); `OPENCODE_FLAGS=all` não liga
   nada além do esperado.
8. **Expiração/renovação:** access JWT/`expires_in`/opaco-com-refresh/opaco-sem-refresh e
   `token: "id"` (reuse só vigente) espelham a tabela do §1.3, com testes sobre o IdP fake;
   sessão longa renova sem reload de config (token fresco por resolve, sem cache congelado).
9. **MCP:** sem token → `needs_auth` com "Sign in to …" e **nenhum** request ao servidor;
   servidor com identity nunca entra no pool nem restaura listing salvo de outra conta
   (espelho dos 7 casos de `mcp/identity.test.ts`).
10. **Paridade de config:** `config.get` devolve `identities`/`identity` intactos (M3.1) e a flag
    continua **off por default no canal release** até o aceite acima estar verde no Actions.

---

## 5. Decisão recomendada

### Opção A — Portar inteiro (oidc + command, fiel ao upstream)

- **Prós:** paridade total com o 2.5.1 (config do dono ajudaria em empresa com `az`/`vault`);
  LiteLLM branch completo; nada de divergência silenciosa para quem lê a spec upstream.
- **Contras:** coloca execução de programa local, disparada por qualquer cliente remoto do HOST e
  com env integral do service (G4), atrás de uma config que pode vir de projeto ou de well-known
  remoto — a lacuna que o próprio upstream admite não ter fechado. O ganho prático para o dono
  (usuário único, sem IT corporativo entregando config) é especulativo; o custo é a maior
  superfície nova do ciclo 2.5.1 depois do secrets (M4).

### Opção B — Só OIDC, sem `CommandEncoded` ✅ recomendada

- **Prós:** cobre o caso real (gateway SSO com browser sign-in: LiteLLM/Kong/Portkey/Entra com
  PKCE) reutilizando primitives já portadas; elimina a única peça de **execução** do batch;
  `command` não entra nem como tipo decodificável-tolerado — config com `type: "command"` gera
  diagnóstico claro em vez de ser descartada em silêncio ou executada.
- **Contras:** divergência documentada do upstream (o tipo some do nosso schema);
  quem usa Vault/`az` como fonte de token continua no `{env:…}`/`{file:…}` de load ou na chave.
  `client_secret` em config permanece (mesmo regime já aceito no MCP OAuth).

### Opção C — Deferir o M3 inteiro

- **Prós:** zero risco novo; M4/secrets e pool-default já são decisões grandes neste ciclo.
- **Contras:** o LiteLLM portado (P4) fica sem o ramo identity (lacuna já marcada no código);
  `config.get` continua **descartando** `identities`/`identity` de quem falar 2.5.1 com o nosso
  HOST (incompatibilidade de ida-e-volta, não só de feature); reabre o batch inteiro depois com o
  mesmo custo de revisão.

### Recomendação

**Opção B, em estágios (M3.1 → M3.5), flag off por default no release, com dois hardenings
sobre o upstream:** (1) rejeitar `type: "command"` no decode com diagnóstico nomeado (em vez de
portar o spawn); (2) preencher `{identity:<id>}` **somente** para a identity que o provider/MCP
nomeia. O `CommandEncoded` volta à mesa só como M3.6 próprio, e só com: gate de origem na
`Entry` (nossa `oc-config` já carrega `path` e `wellknown` por documento — command só de config
local/global ou managed, **nunca** de projeto ou well-known), spawn com `env_clear` + env mínimo
ao estilo do shell service (não o `extendEnv: true` upstream), e policy dedicada. Sem isso, exec
por config remota num HOST exposto na LAN não se justifica para um produto de um dono só.

---

## Apêndice — referências verificáveis

- Upstream: `specs/v2/identities.md`; `packages/core/src/identity.ts`;
  `packages/core/src/identity/oidc.ts`; `packages/schema/src/config/identity.ts`;
  `packages/core/test/{identity.test.ts,mcp/identity.test.ts,fixture/oidc.ts}`;
  diffs `7dd7f48be` (46 arq.) e `97d74beb6` (fix de routing).
- Nosso lado: `docs/UPGRADE-2.5.1.md` (M3, §3/§4); `docs/HOST.md` §4–§6 (G4/G11, env não-scrubado);
  `research/openapi-2.5.1.md` §3.2/§5.4; `crates/oc-server/src/generated.rs` (tipos G1);
  `crates/oc-config/src/{schema,normalize,flag,fold,redact,load}.rs`;
  `crates/oc-ai/src/credentials/{integration,callback,pkce,redirect,page}.rs`;
  `crates/oc-mcp/src/oauth/{connect,discovery,refresh}.rs`, `manager.rs`, `config.rs`;
  `crates/oc-core/src/{integrations,models,mcp,litellm}.rs` (lacuna M3 marcada em `litellm.rs:16-18`).
