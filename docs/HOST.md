# 🖥️ HOST — o binário como servidor do dispositivo

> **Decisão do dono (2026-12-10): este fork é proprietário e de uso próprio.**
> O produto deste repo não é "um cliente opencode a mais": é o **backend de IA
> único do POCO X7 Pro (`rodin`)**. Um processo só (`OpenCode-Rodin serve
> --service`) serve sessões, config, MCPs, permissões e execução de tools para
> **todos** os clientes do aparelho e das máquinas que alcançam o device.
> Este documento é a referência do produto; a operação de rede/boot do aparelho
> (interfaces, NCM, WireGuard, script de boot) mora em
> `~/Projetos/NetHunTech/docs/OPENCODE-HOST.md` (doc do device, não do repo).

## 1. Política do fork (permanente)

- **Fork proprietário, sentido próprio.** Não abrimos PR nem oferecemos código
  ao `sphinxid/ocd` (o PR #8 ficou sem resposta do mantenedor e o assunto foi
  encerrado por decisão do dono em 2026-12-10). Não comunicamos upstream o que
  fazemos aqui.
- **Duas fontes, papéis diferentes:**
  - `anomalyco/opencode` (mainline TS) é a **fonte de correção** — é contra ela
    que a paridade se mede e de onde vêm as versões (`v2.4.6`, `v2.5.1`, …).
  - `sphinxid/ocd` (port Rust) é **fonte de peças** — garimpamos o `main` dele
    em busca de trabalho reutilizável (ex.: Code Mode sessions) e trazemos para
    cá com as devidas adaptações rodin, em batches próprios com gates próprios.
- **Até a Anomaly consolidar o Rust dela** (o `packages/cli-rs` segue preview
  manual, não é o `opencode` de release), **este fork é o produto Rust do
  device**: binário único aarch64/Arch-glibc, `cortex-a725`, `mimalloc`.
  O `cli-rs`/`opencode-native` é referência de consulta (no device, `opencode3`),
  nunca dependência. Ele é monitorado como **ponte futura**: quando a Anomaly
  consolidar o Rust dela em release oficial, reavaliamos substituir este fork
  por ele; até lá o produto é o nosso, e toda a personalização rodin (build,
  allocator, workflows) é mantida em todos os workflows do repo.
- **Um workflow de release por vez:** só disparamos os workflows rodin
  (`test-rodin`, `release-rodin`, `tournament-rodin`) — todos `workflow_dispatch`.

## 2. Princípio HOST

1. **Um binário serve o aparelho inteiro.** O serviço em background é o dono
   das sessões, das credenciais de provider, dos MCPs e das permissões.
2. **Todo cliente conecta nele** — TUI local, `run`/`mini`, WebUI do navegador,
   app Android oficial (`ai.opencode.mobilecode`), OpenBot, ACP de editores/
   agentes e clientes em outras máquinas. Cliente nunca sobe servidor próprio
   quando o serviço existe (a resolução padrão já faz isso — §3).
3. **Escuta nas interfaces confiáveis** (loopback + LAN + USB-NCM + VPN/hotspot),
   não só em `127.0.0.1` — via config persistente do serviço (§5), nunca por
   default silencioso.
4. **Modelo via serviço:** a credencial do provider fica no `auth` do serviço;
   cliente nenhum carrega chave de modelo.
5. **Eficiência:** 1 servidor compartilhado serve N clientes baratos. Servidor
   privado por cliente (`--standalone`/`serve --stdio`) é exceção de
   isolamento/debug, não o caminho de automação.

## 3. Arquitetura cliente/serviço (como o código faz hoje)

Verificado em leitura de código em 2026-12-10 (`crates/ocd/src/connection.rs`,
`crates/ocd/src/serve.rs`, `crates/oc-server/src/service.rs`):

| Modo | O que é | Papel no desenho HOST |
|---|---|---|
| `serve --service` | Serviço compartilhado: eleição por porta fixa, registro de descoberta, watchdog | **O host** (1 processo) |
| `serve` (plain) | Servidor foreground avulso | Supervisão manual/debug |
| `serve --stdio` | Servidor privado filho de um cliente (lease por stdin EOF) | Por cliente — **evitar em automação** |
| `service start/stop/status/get/set/unset` | Gerência + config persistente do serviço | Operação do host |
| TUI / `run` / `mini` | Clientes: descobrem o serviço ou sobem o serviço (§3.1) | Consumidores |
| `acp` | **Exceção:** sempre spawna `serve --stdio` privado próprio, ignorando o serviço (gap G10) | ~1 servidor/cliente ACP |
| `api`, `models`, `session`, `mcp`, `auth`, `stats` | Administração via API do serviço | Operação |

### 3.1 Resolução de conexão (o coração do desenho)

`connection::resolve` (`crates/ocd/src/connection.rs:158`) decide nesta ordem:

1. `--server <url>` (ou `settings.server`) → usa aquele host, com health-check
   e erros legíveis de auth/transporte. `--server` + `--standalone` juntos = erro.
2. `--standalone` explícito **ou** serviço desabilitado na config → sobe um
   servidor privado filho (`serve --stdio`, lease por stdin).
3. **Default (autostart):** `service::ensure` — encontra o serviço rodando
   (qualquer versão, com mismatch modes `Ignore`/`Replace`/`Error`) ou
   **sobe o serviço compartilhado**. Primeiro cliente do boot liga o host;
   os outros só conectam. É o comportamento que o desenho HOST precisa.
4. **`run` one-off (`autostart=false`):** usa o serviço se houver; **se não
   houver, sobe um privado standalone** em vez de deixar um serviço novo
   rodando (`connection.rs:204-213`). Correto para comandos efêmeros, mas é o
   caminho que explode RAM quando automação roda `run` com o serviço fora do
   ar — automação deve garantir o serviço de pé ou passar `--server`.

> O `acp` **não** passa por esta resolução: ele sempre sobe um servidor
> privado `--stdio` próprio (`crates/ocd/src/acp.rs:3000`) — gap G10.

A eleição do serviço é por **bind da porta fixa** (`serve.rs:179-224`): quem
binda, vence; concorrentes sondam o incumbente por até 15 s e desistem em
silêncio (`Ok(0)`). Registro de descoberta em
`~/.local/state/opencode/service.json` (release channel), escrita atômica com
modo `0600` (`oc-server/src/service.rs:99-120`), watchdog de 5 s: se o registro
for substituído/apagado, o serviço encerra (`service.rs:138-153`).

## 4. Autenticação e segredos

> Decisão do dono: quem conecta é sempre ele (ou máquina dele). A senha é a
> credencial dele para parear os próprios clientes — não uma barreira de
> produto. A prioridade do desenho é o serviço **alcançável de qualquer
> máquina da rede dele** (PC, outros celulares, WebUI) servindo os modelos
> hospedados no phone; a senha fixa só existe para essas conexões não
> precisarem de re-pareamento a cada boot.

- **Senha do serviço:** no modo `--service`, a credencial é o campo
  `password` da config persistente — fixada com `service set password …` ou
  gerada (32 bytes base64url, `oc-server/src/service.rs:156`) e persistida na
  primeira escuta (`serve.rs:176,226-228`); pareamentos sobrevivem a restart.
  ⚠️ `OPENCODE_PASSWORD` via `service set env` **não** vira a senha do service
  (env só vale nos modos plain/`--stdio`, `serve.rs:104-115`) — o procedimento
  correto de senha fixa é `service set password` (gap G4).
- **Comparação em tempo constante:** senha via SHA-256 + `ct_eq`
  (`auth.rs:225-229`); tokens de sessão/pairing são HMAC-SHA256 com TTL de
  30 dias (`auth.rs:19,126-145`), revogados trocando a senha. Usuário fixo
  `opencode`, Basic ou `auth_token`.
- **Scrub de env:** o caminho cliente→sessão local remove as senhas do
  ambiente (`session_env`, `connection.rs:153-156`, usado em
  `commands/mod.rs:144`), o shell roda com `env_clear` + env curado da sessão
  (`oc-tools/src/shell/service.rs:560`), e o modo `--stdio` remove as senhas
  do próprio processo (`serve.rs:105-110`). **No modo service o env do
  processo não é scrubado** (review 2026-12-10): variáveis de `service set env`
  entram no processo do serviço e sidecars spawnados por ele herdam o env —
  o plugin host (bun) roda sem `env_clear`
  (`crates/oc-plugin/src/host.rs`). Sessões locais via TUI usam o caminho
  scrubado; sessões servidas pelo service dependem do env montado pelo
  runtime — tratar vazamento como possível até prova em contrário (gap G4).
- **Dois arquivos, não confundir:** a *config* persistente do serviço
  (hostname/porta/senha/env/cors — a que `service set` edita) e o *registro*
  de descoberta em `~/.local/state/opencode/service.json` (url+pid+senha,
  `0600`, lido pelos clientes locais). Ambos são credencial: nunca logar o
  valor de `service get` de senha/env sensível, nunca versionar.

## 5. Rede: onde o host escuta

- **Defaults são loopback por design upstream**: `serve` plain escuta
  `127.0.0.1` (porta 4096 varrendo para cima se ocupada —
  `oc-server/src/server.rs:23,56`); o service usa hostname da config ou
  `127.0.0.1`, porta fixa do canal (`0xC0DE` = 49374 no `latest` —
  `oc-server/src/service.rs:34-43`).
- **Virar host é config, não código** (o suporte já existe):
  `service set hostname 0.0.0.0` + `service set port 4096` + senha fixa via
  `service set password …` (campo da config — `service set env
  OPENCODE_PASSWORD` **não** muda a credencial do service, gap G4), depois
  `service restart`.
  Checklist completo e superfícies (LAN, USB-NCM via `nh`, hotspot, WireGuard,
  `pair --remote`) estão no doc do device (`NetHunTech/docs/OPENCODE-HOST.md`
  §§5–6,10) — este repo não duplica rota de rede de Android.
- **CORS em modo predicado** (`oc-server/src/cors.rs`): origens
  `localhost`/`127.0.0.1`/`tauri`/`oc://renderer`/`*.opencode.ai` sempre
  passam; WebUI servida pelo próprio host passa por same-host em qualquer IP;
  origens cross-origin de terceiros na LAN exigem `--cors`/config explícita.
- **Sem TLS no listener.** O server é HTTP puro; Basic e tokens de sessão
  trafegam em claro. Na prática do desenho (rede do dono, ele é quem conecta)
  isso é risco aceito em troca de conexão direta de qualquer máquina dele ao
  host do phone; fora das interfaces confiáveis, o caminho é túnel
  (`pair --remote` via OpenTunnel) ou VPN — a senha autentica, não cifra.
- **Porta do canal bate com o server upstream:** `latest` → 49374 é a mesma
  do `opencode` TS e do `cli-rs` (medido em 2026-12-10: o server embutido do
  preview.5 não sobe com o service rodin no ar). No device, um service por vez.

## 6. Gaps do review (2026-12-10) — o que separa o código do desenho HOST

| # | Gap | Severidade p/ o desenho | Estado |
|---|---|---|---|
| G1 | Default loopback em todo modo (`serve.rs:116,170`, `server.rs:56`) | O host exige config manual (§5); esquecer = serviço invisível na LAN | Aceito (paridade upstream); documentado aqui |
| G2 | `serve` plain gera **senha nova por boot** e a imprime no stdout (`serve.rs:114,145`) | Host via plain serve invalida pareamentos a cada restart; o modo certo é `--service` | Aceito; automação proibida de usar plain como host |
| G3 | `run` one-off sobe **servidor privado** se o serviço estiver fora (`connection.rs:206`) | RAM por invocação; OpenBot/scripts devem mirar o serviço (`--server`/descoberta) | Aceito; regra operacional |
| G4 | **Env não-scrubado no service + senha-por-env ineficaz:** `service set env OPENCODE_PASSWORD` não muda a credencial Basic (vale o campo `password`); env do processo do serviço é herdado por sidecars (plugin host sem `env_clear`) | Procedimento de senha fixa errado + segredo vazável a subprocessos do serviço | **Confirmado no review 2026-12-10** — usar `service set password`; não colocar segredo em `service set env` |
| G10 | **`acp` sempre spawna servidor privado** (`acp.rs:3000` → `Standalone::start`), sem `--server`/descoberta | ~200 MB por cliente ACP mesmo com o host de pé — fere §2.5 | Aceito (paridade upstream); automação deve evitar ACP por sessão ou aceitar o custo |
| G11 | Pair: código single-use (5 min) vira **sessão de 30 dias**; cookie sem `Secure`; link `--remote` confere essa sessão a quem o obtém | Vazamento do link = agente por 30 dias | Aceito na rede/telefone do dono; não compartilhar link `pair --remote` |
| G12 | Machine-link: com `experimental.machines` on, estranho abre handshake Noise sem credencial (teto de 32 simultâneos) | Superfície de DoS de CPU de handshake na LAN; sem leitura sem chave/invite | Aceito; não ligar `machines` em host exposto sem necessidade |
| G13 | WebUI: servida **antes da auth** (shell/assets públicos, API protegida); archive vazio no build = 404 silencioso em tudo; CSP `connect-src *`, sem `frame-ancestors` | Host pode subir sem WebUI sem erro visível; CSP permissiva por desenho upstream | Aceito; release rodin sempre com job `web-ui` presente |
| G14 | Shutdown: **SIGHUP mata o service detached sem cleanup** (sem TTY); deadline de 10 s pode preemptar a remoção do registro (stale até o próximo `ensure`) | Registro fantasma pós-kill; restart fãs três semânticas PTY (Clear × Handoff) | Aceito; em automação usar SIGTERM (`service stop`), nunca SIGHUP/kill -9 |
| G5 | **Sem TLS** no listener (HTTP puro) | Na rede do dono o tráfego é dele; fora dela, credencial/sessão em claro a quem observar a LAN | Aceito na rede dele; fora dela túnel (`pair --remote`) ou VPN (§5) |
| G6 | Watchdog derruba o serviço se o registro sumir/corromper (`service.rs:142`) | Limpeza de state/tmp mata o host (fail-closed, frágil) | Aceito; não limpar `~/.local/state/opencode` |
| G7 | Porta de serviço derivada do canal = colide com TS/`cli-rs` | Dois services não coexistem na porta default | Aceito; `opencode3` é consulta, não cliente |
| G8 | Eleição: bind-teste → drop → bind real (TOCTOU) | Mitigado pelo loop com sonda ao incumbente (15 s) | OK, sem ação |
| G9 | CORS cross-origin na LAN exige config explícita | WebUI de terceiros não conecta sem `--cors` | OK (same-origin funciona) |

Pontos fortes já no código, para não regredir: eleição por porta fixa com
sonda ao incumbente, registro `0600` atômico, senha de serviço persistida,
comparação em tempo constante, tokens HMAC com revogação pela troca de senha,
`session_env` sem senhas, shell com `env_clear`, WebUI embutida com CSP e
fallback SPA (`oc-server/src/webui.rs`).

## 7. Eficiência do desenho (medido)

- **1 serviço serve N clientes:** medido no device em 2026-12-10 (doc do
  device §4): service quente ~417 MB de RSS, clientes TUI/`run` de 27–35 MB,
  plugin host (bun) e PTY como satélites do serviço, app Android oficial como
  cliente permanente (~106 MB no lado dela).
- O custo explode quando cada automação sobe `serve --stdio` privado
  (~200 MB por ACP no histórico) — regra §2.5.
- O tuning é do binário: `mimalloc` vencedor do torneio no aparelho
  (139 MiB retidos pós-burst vs 334 MiB glibc — `docs/LTS-RODIN.md`) e
  `-C target-cpu=cortex-a725` só no job rodin. Comparativo útil medido em
  2026-12-10: o pacote `cli-rs` preview.5 ocupa 356 MB em disco (TUI 100 MB +
  server TS 256 MB) contra 99 MB do `OpenCode-Rodin` tudo-em-um; o server TS
  embutido dele mediu 334 MB de RSS idle aqui.

## 8. Fluxo permanente de atualização (sentido do fork)

1. **Fetch** de `sphinxid/ocd` (peças) e da mainline `anomalyco/opencode`
   (correção) — remotes locais só fazem sentido com esse papel
   (`docs/UPSTREAM.md`).
2. **Garimpo seletivo:** o que o ocd fez de novo e falta aqui entra como batch
   próprio adaptado (nunca merge cego de ports paralelos da mesma versão);
   o que já portamos fica como conferência via fixtures de paridade dele.
3. **Via completa pela mainline:** triagem do diff entre tags →
   `docs/UPGRADE-<x.y.z>.md` → batches → gates `test-rodin` → release
   `release-rodin` → instalação com `.bak` → docs de pinos atualizadas.
4. **Cravar LTS** = branch única renomeada para a versão (`lts/2.5.1` quando
   o binário virar 2.5.1), seguindo o precedente do rename 2.4.5→2.4.6.

### 8.1 Garimpo do ciclo 2.4.6 do ocd — resíduo verificado (2026-12-10)

Cruzamento arquivo a arquivo (`dbe2549` → `lts/2.4.6` × `upstream/main@0addc40`)
mostrou que o resíduo real é menor que o diff dele — vários itens já portamos
semanticamente (`home_memory`, auth/key/fits do machine C4, tabela `artifact`
via SQL no oc-core, classify, Dropbox MCP, migrations `codemode_repl`). O que
falta, em ordem de reuso:

1. **Sign-in callback + PKCE** (`05a847e`/`fbe39f7`): 5 arquivos limpos, −15
   linhas — paridade de página e verifier sem viés. Trivial.
2. **Websearch parsing leniente** (`9f8872e`, escopo websearch): 6 arquivos
   limpos em `oc-tools/src/websearch/` (o Dropbox do mesmo commit já está aqui).
3. **`session_search/search.rs`** (fatia de `98a6ad9`): ~33 linhas de
   otimização (parse único de termos + fast-path ASCII). **Não** reaplicar o
   `home_memory.rs` — já portado, com filtro `is_interrupt` nosso a mais.
4. **Machine residual + tunnel 0.6.2** (`84806c7` + fatia S4): lanes em
   `frames.rs`, prioritize no link, drain/`pipe_stdin`/log no driver (merge
   manual sobre o C4). Sem vuln de auth pendente — auth/key/fits já são nossos.
5. **Artifacts (`f8a1cb8`):** decisão antes de portar — manter nosso SQL cru
   no oc-core portando só os comportamentos (destination pinning,
   permissão `artifact_publish`, tools com `directory`), ou adotar o módulo
   tipado `oc-storage/artifact.rs` como refactor dedicado.
6. **Code Mode sessions (C7, XL):** `session.rs`/`snapshot.rs` não existem
   aqui; interp/parser byte-idênticos à base, psychoscript segue 0.11.
   Ordem interna: `2b287bc` (fixtures + `coerce.rs`) → `df1da61` (sessões
   persistentes) → `aa39e2a` (codec snapshot), como batch próprio com bateria
   de fixtures. As tabelas `codemode_repl_*` e a flag já existem no fork.

Para o ciclo **2.5.1** (triagem 2026-12-10: 204 commits, ~101 não tocam o
binário — `cli-rs` 46 fora de escopo, flakes de teste 42, docs 16): os riscos
de compatibilidade têm nome — commit `secrets` (72 arquivos: DB `env_secret`,
API, evento, redação/injeção de env; portar-ou-deferir **inteiro**), MCP Apps
(fundação separável do display WebUI), identities OIDC (revisão de segurança),
e o flip `pool MCP remoto por default` (gate de decisão **com medição no
device** — é a nossa métrica). E o bump do pin da WebUI
(`UPSTREAM_COMMIT=9f37636` em `scripts/build-web-ui.sh` + 4 workflows) vai
**por último**, depois da fundação — rebuild antes dela degrada em silêncio.

## 9. Referências

- Operação do aparelho (interfaces, boot, checklist de rede):
  `~/Projetos/NetHunTech/docs/OPENCODE-HOST.md`
- Identidade, remotes e pinos: `docs/UPSTREAM.md`
- Estado do port e próximo passo: `docs/STATE.md`
- Experimentos e perfil de build do binário: `docs/LTS-RODIN.md`
- Lei operacional (batches, verificação, Actions): `docs/MODUS-OPERANDI.md`
- Compatibilidade e paridade medidas: `docs/COMPATIBILITY.md`, `docs/PARITY.md`
