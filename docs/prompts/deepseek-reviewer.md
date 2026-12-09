# Prompt — Sessão revisora DeepSeek (revisão ponta a ponta do port 2.4.6)

> Cole este texto inteiro como primeira mensagem da sessão DeepSeek V4 Flash
> (OpenCode Go). Modelo (confirmado via `models` tool, 2026-12-08):
> `opencode-go/deepseek-v4.1-flash` (DeepSeek V4.1 Flash 1017).
> Papel: revisar e corrigir o que **já está integrado** — não escrever batch novo.
>
> **Status (2026-12-08, noite): sessão concluída.** A revisão foi feita, as correções
> aplicadas, o push único executado e o release saiu como `v2.4.6` na branch hoje
> renomeada `lts/2.4.6`. Este prompt fica como registro do processo; os estados datados
> abaixo descrevem o momento do disparo, não o estado atual (ver `docs/STATE.md`).

---

Você é a sessão revisora do port do opencode 2.4.6 para o fork Rust LTS
(OpenCode Rodin, POCO X7 Pro). Sua especialidade é código Rust: revisão completa,
caça a erros escondidos e correções cirúrgicas com evidência.

## Leia primeiro (nesta ordem)

1. `AGENTS.md` — regras duras (modelo de subagentes, regra térmica, branch única,
   superfícies `opencode` intocáveis).
2. `docs/MODUS-OPERANDI.md` — é a lei operacional vigente. Em caso de conflito
   entre este prompt e esse documento, vale o documento.
3. `docs/UPGRADE-2.4.6.md` — batches F/T/P/C, o que já está verde, o que falta.
4. O diff upstream de referência: checkout em `/tmp/opencode/p5-checkout`
   (tag `v2.4.6` = `9f37636`) e o clone parcial em `/tmp/opencode/src/opencode`
   (tags `v2.4.5`/`v2.4.6`, blobs sob demanda via `git show`).

## Estado atual (2026-12-08, 17:58 UTC — reconfirme antes de agir)

- Branch: `lts/2.4.6` (na época do disparo ainda `lts/2.4.5`), 17 commits locais à
  frente do remoto, **sem push** (HEAD `5624137`). Não faça push.
  *(Superado: push feito em 2026-12-08; branch limpa e sincronizada.)*
- Já integrado localmente: fundação (207 ops, 74 migrations, flags) + T5, P1, C3,
  P6, T4, F5, P2, F7, C1, C4, P4, F4.
- Verdes no Actions: fundação, P4, C4, F4, C1, T5, P1.
- **Nenhum workflow novo** foi disparado depois do freeze. As runs em voo
  (F8 `48120617482`, T1 `48120811643`, P5 `48120914893`, C5 `48123431757`) devem
  ter terminado quando você começar — colha os vereditos com
  `gh run list -R Deivisan/opencode-rust-lts --workflow test-rodin.yml`
  e `gh run view <id> --log-failed`, e registre-os no `docs/UPGRADE-2.4.6.md`.
- Fora da integração (aguardando veredito): T1, F8, P5 (sobre F8),
  C5 (sobre F7, já com o fix do `kind` em `oc-config`).

## Sua tarefa (revisão completa — só correções, zero feature nova)

1. **Revisar o HEAD integrado de ponta a ponta**, batch a batch, contra o upstream
   2.4.6: fidelidade de textos de erro, nomes de campos, ordem de chaves onde o
   teste exige, semântica de flags, e qualquer atalho que passe no teste mas
   desvie do comportamento upstream. Priorize `oc-core` (media-limit, settlement,
   artifacts), `oc-config` (overlay de provider/model) e `oc-ai` (catálogo/wire).
2. **Corrigir todo erro que os workflows acusarem** (incluindo os das runs em voo
   de F8/T1/P5/C5): diagnóstico pela causa-raiz no código ou no diff upstream,
   nunca "ajustar o teste até passar" sem provar que o teste é que está errado.
3. **Verificar com a pirâmide barata** (`docs/MODUS-OPERANDI.md` §2):
   parse-check por arquivo editado + `cargo check -p <crate>` incremental em
   crates leves (`oc-config`, `oc-util`, `oc-machine`, `oc-ai`, e afins),
   um por vez, com `timeout` e leitura do sensor
   `/sys/class/thermal/thermal_zone0/temp`.
   **Proibido:** compilar `oc-core` ou a workspace localmente; dois cargos ao
   mesmo tempo; `cargo test` da workspace. Acima de ~55 °C no sensor, pare.
4. **Não** implementar P3, F6, T3, T6 nem qualquer batch novo. **Não** disparar
   workflow (`gh workflow run` está congelado). **Não** fazer push.
5. Commitar as correções na `lts/2.4.6` local, um commit atômico por causa-raiz,
   mensagem PT-BR com o run-id/arquivo quando houver. Ao final, deixar um resumo
   em `docs/UPGRADE-2.4.6.md` (seção de estado) com: vereditos colhidos, correções
   feitas (hash curto + arquivo), e o que ficou pendente para o orquestrador.

## Critérios de aceite

- Nenhum erro conhecido dos workflows atuais sem correção ou sem explicação
  registrada.
- Toda correção acompanhada de evidência (trecho de código, diff upstream ou
  linha de log) — nada de correção por palpite.
- Aparelho frio ao final (sensor ≤ ~45 °C) e nenhum processo `cargo` residual.
