# OpenCode Rodin no PC: revisão da LTS e medição de memória

**16 de dezembro de 2026 · Linux x86-64 · Base:** [`lts/2.5.1` em `9b1ef00`](https://github.com/Deivisan/opencode-rust-lts/tree/9b1ef0080232deb69cf5953b7594a881da134e83).

**Decisão:** manter o Rodin como servidor. Avaliar a versão `rodin.4` genérica em ambiente isolado antes de substituir a `.3`. Tratar a atualização do PTY como trabalho separado. Para quem quer a nova interface, o cliente de terminal é o **OpenCode Native** e o aplicativo gráfico é o **OpenCode Dev**. Nenhum dos dois, por si só, substitui o servidor Rust do fork.

A medição passiva encontrou **936,06 MiB de PSS no processo do Rodin** e **25,71 MiB no processo auxiliar PTY**. O primeiro é o ponto de partida para investigar RAM nesta amostra. Não foi possível cronometrar um A/B: o executável oficial `opencode-native` não estava nos locais de instalação, cache, downloads e builds verificados. Atribuir-lhe os números do PTY ou do aplicativo gráfico daria uma comparação falsa.

## 1. O que comparar

| Componente | Versão de referência | Função e evidência |
|---|---|---|
| Rodin LTS, `ocd` | [`v2.5.1-rodin.3`](https://github.com/Deivisan/opencode-rust-lts/releases/tag/v2.5.1-rodin.3) observada; [`.4`](https://github.com/Deivisan/opencode-rust-lts/releases/tag/v2.5.1-rodin.4) publicada | Fork de [sphinxid/ocd](https://github.com/sphinxid/ocd). CLI, TUI, servidor e WebUI no produto. O [desenho do host](HOST.md#L12-L31) prioriza servir vários clientes. |
| OpenCode Native, `opencode-native` | [`0.1.0-preview.6`](https://github.com/anomalyco/opencode/releases/tag/cli-rs-v0.1.0-preview.6), 11/12 | Cliente de terminal em Rust. O pacote inclui o servidor [`opencode 2.5.1`](https://github.com/anomalyco/opencode/releases/tag/v2.5.1), em TypeScript, separado. Pode reutilizar um serviço já ativo. [Como escolhe o servidor](https://github.com/anomalyco/opencode/blob/b1232dda957549f35ad31a5012b1f4ea25302f31/packages/cli-rs/README.md#L18-L22). |
| `opencode-pty` | [`0.6.1`, protocolo 9](https://github.com/anomalyco/opencode/releases/tag/process-daemon-v0.6.1), 11/12 | Daemon de terminais e processos persistentes. Não é uma TUI nem um agente. O fork fixa `0.6.0`, também protocolo 9. |
| OpenCode (Rune) → OpenCode Dev | [`dev-611`](https://github.com/anomalyco/opencode-rune/releases/tag/v0.0.0-dev-611), 16/12 | A [PR 4112](https://github.com/anomalyco/opencode-rune/pull/4112) confirma o encerramento do app laranja e a continuidade da interface Rune no OpenCode Dev azul. Esse canal é do desktop, não do PTY. |

Portanto, existem dois “seis”: a prévia **.6** do cliente e a série **0.6.x** do auxiliar. Para responder “qual consome menos RAM como solução completa?”, comparar **cliente + servidor + auxiliares** de cada lado. Para responder “qual interface é mais rápida?”, manter o servidor e a carga iguais, se os clientes forem compatíveis. Para comparar interfaces gráficas, usar dois clientes gráficos.

## 2. Branch, proveniência e atualização

O remoto tinha duas branches na consulta. A matriz de PC está na própria **`lts/2.5.1`**, não numa branch `pc`. A [`lts/2.5.1-pocoserver`](https://github.com/Deivisan/opencode-rust-lts/tree/ba27d4007bb8057510e291a919df91ad51936c83) é a edição do POCO X5 e não é a base desta revisão. Um build local identificado em `target` era AArch64, não um segundo executável x86-64.

### Evidência dos binários

- **Rodin x64:** o SHA-256 do arquivo compactado `ocd-v2.5.1-rodin.3-linux-x64.tar.gz` coincide com o publicado no GitHub. O ELF extraído em fluxo, o executável instalado e o executável do processo ativo têm o mesmo SHA-256. Isso identifica o conteúdo de [`9640124`](https://github.com/Deivisan/opencode-rust-lts/commit/964012416ebfe27e47119297d4e0e947b6800579), não prova onde ocorreu a compilação.
- **PTY:** o ELF ativo coincide com o hash GNU x64 do [resolvedor do fork](../crates/oc-persistent-pty/src/binary.rs#L26-L69). O [protocolo esperado](../crates/oc-persistent-pty/src/frame.rs#L12) é 9.
- **Desktop:** no exemplar verificado, um AppImage nomeado `dev-592` bateu com o digest público de [`dev-595`](https://github.com/anomalyco/opencode-rune/releases/tag/v0.0.0-dev-595), não com [`dev-592`](https://github.com/anomalyco/opencode-rune/releases/tag/v0.0.0-dev-592). O nome do arquivo não basta para uma comparação de versões. O lançador consultaria ou iniciaria o serviço antes de abrir a GUI; não foi chamado.

| Artefato | SHA-256 | Verificação |
|---|---|---|
| `rodin.3-linux-x64` tar.gz | `17c7fc65e96037927721279e3a07a5f185b331c565c324c277e88796fe01da92` | Arquivo local e release |
| `rodin.3` ELF x64 | `9cedf5a870db082f2b8ae8c62f4f48a3003a03fcbe3e10ac7cccec2ecb21909f` | Pacote, instalação e processo |
| PTY 0.6.0 ELF x64 | `3a781ac5ff8bc189d229149f73a9555c82d4bc8a27c7642240859411cc5f0049` | Pin de código, cache e processo |
| `rodin.4-linux-x64` tar.gz | `d285625e9e12a9928605712674d2fdbc42a4b4a684082c656d0069167400507d` | Metadado público, não baixado |
| `rodin.4-linux-x64-avx2` tar.gz | `8d5be05e8b6fc7be5f4051480a6921b908d5d3de3d80855c057989b1957aad22` | Metadado público, não baixado |
| `opencode-native-0.1.0-preview.6-x86_64-unknown-linux-gnu.tar.gz` | `342536c0bee0af6d2065b15494c928492b64f1ddd1651f05a58a49e390bd488e` | Metadado público, não baixado |

Os hashes acima registram os artefatos desta consulta. Antes de qualquer instalação futura, reconferir origem, tag e digest do ativo correspondente. Não comparar o hash do tarball ao do ELF.

### De .3 para .4: o que muda de verdade

1. **Produto.** A [diferença entre as tags](https://github.com/Deivisan/opencode-rust-lts/compare/v2.5.1-rodin.3...v2.5.1-rodin.4) inclui identidades por comando, segredos de ambiente opcionais, migração de dados e tratamento de saída. A WebUI 2.5.1 já existia na `.3`. A [nota de instalação da .4](STATE.md#L57-L80) documenta o dispositivo, não comprova atualização de todos os PCs. Não há ganho de velocidade demonstrado nessa troca.
2. **Entrega.** A tag `.4` aponta a [`5f1a3ac`](https://github.com/Deivisan/opencode-rust-lts/commit/5f1a3ac096f7afb2f88002c39fcc92bad8f5a463). O [teste Rodin](https://github.com/Deivisan/opencode-rust-lts/actions/runs/48903521578) passou. O [primeiro workflow geral](https://github.com/Deivisan/opencode-rust-lts/actions/runs/48906868115) foi cancelado, mas a [execução manual posterior](https://github.com/Deivisan/opencode-rust-lts/actions/runs/48910524289) passou, inclusive WebUI, x64 genérico e x64 AVX2. A revisão do workflow foi `b13f6a0`; o [checkout do build](../.github/workflows/release.yml#L138-L143) usa a tag informada. Isso comprova empacotamento no CI, não estabilidade sob carga no PC.
3. **CPU.** A [matriz](../.github/workflows/release.yml#L115-L137) oferece o genérico e um alvo `x86-64-v3`, que exige mais que a instrução AVX2 isolada. Comparar primeiro `.3` genérico × `.4` genérico; só depois `.4` genérico × `.4` v3. Misturar revisão e alvo impede atribuir a diferença.
4. **Canal de atualização.** O [atualizador](../crates/ocd/src/release.rs#L29-L32) consulta `sphinxid/ocd`, não as releases do Rodin. Além disso, a [identificação da variante](../crates/ocd/src/release.rs#L425-L442) usa `linux-x64` por padrão; a [matriz principal](../.github/workflows/release.yml#L164-L183) passa os flags da CPU e não declara `OCD_RELEASE_PLATFORM`. Não confiar em `ocd upgrade` para manter origem e variante. O [comando pode reiniciar o serviço](../crates/ocd/src/commands/upgrade.rs#L146-L150) se efetivar a troca.
5. **PTY.** Atualizar o Rodin para `.4` **não** aplica a correção do PTY 0.6.1. A [PR 69530](https://github.com/anomalyco/opencode/pull/69530) libera recursos de comandos encerrados executados por pipes. É relevante para hosts longevos, mas não explica por si só o PSS observado no processo principal. Avaliar o novo pin com integridade por plataforma, persistência de saída, código de saída e reconexão. Protocolo comum não garante equivalência.

## 3. RAM observada e limites da medição

Cinco leituras de cada processo já aberto, a intervalos de dois segundos, cobrindo cerca de oito segundos. Mesmos executáveis, inodes e início de processo ao longo da janela. Fontes: `/proc/<pid>/smaps_rollup` e `/proc/<pid>/status`, com KiB divididos por 1.024. Medianas em MiB. Mínimo e máximo coincidiram com a mediana na precisão mostrada.

| Processo | RSS | PSS | SwapPss | VmHWM |
|---|---:|---:|---:|---:|
| Rodin `ocd`, .3 genérico | 939,61 | 936,06 | 71,46 | 1.229,05 |
| Auxiliar `opencode-pty`, 0.6.0 | 27,70 | 25,71 | 2,91 | 27,70 |

**Como ler:** RSS inclui páginas residentes compartilhadas; PSS divide a parcela compartilhada entre processos. A soma de PSS destes dois processos foi **961,77 MiB**, não o consumo de toda a árvore de programas. SwapPss não é RAM residente. VmHWM é o maior RSS registrado desde o início do processo, não o pico ocorrido nestes oito segundos. Não somar picos independentes.

A proximidade entre RSS e PSS no Rodin indica que descontar compartilhamento muda pouco a estimativa nesta janela. O recorte não distingue histórico de sessões, caches, buffers vivos ou memória retida pelo alocador. Não demonstra ociosidade, vazamento nem estabilidade de longo prazo. Também não autoriza comparar o processo já aquecido com os [números históricos do README](../README.md#L79-L95), obtidos com outras versões e cargas.

| Pergunta de benchmark | Resultado |
|---|---|
| Quanto ocupam os dois processos abertos? | Medição passiva acima. |
| Qual CLI inicia mais rápido? | Não medido. Falta o cliente nativo verificado para x86-64. |
| Qual solução fica pronta e permanece mais leve? | Não medido. Exige servidores descartáveis e árvore completa. |
| A versão AVX2 compensa? | Não medido. A existência do pacote não quantifica ganho. |

## 4. Revisão dos fluxos de uso

### Escolha do modelo e esforço

A [seleção no runner](../crates/oc-core/src/runner.rs#L1135-L1161) usa a referência da sessão ou, na ausência dela, o modelo do agente se estiver disponível. Sem ambos, o [resolvedor](../crates/oc-core/src/models.rs#L1208-L1277) considera o último modelo utilizável da sessão antes do padrão. O padrão pode vir da configuração, de uma sessão principal recente ou do catálogo. **Trocar a configuração global não garante trocar o modelo de uma sessão aberta.** Uma referência explícita que desapareceu do catálogo não é equivalente a uma preferência global indisponível.

O [hook de resolução](../crates/oc-core/src/models.rs#L1149-L1191) admite outro modelo do mesmo provedor, enquanto a [política de ferramentas](../crates/oc-core/src/runner.rs#L740-L759) considera a seleção anterior ao roteamento. Para diagnóstico, registrar separadamente modelo pedido, variante, origem da escolha e modelo efetivo. Não deduzir custo, esforço ou ferramentas pelo rótulo do seletor.

### Subagentes: herança, retomada e fim do trabalho

- Na [criação de um filho](../crates/oc-tools/src/tools/subagent.rs#L195-L258), a preferência é argumento explícito → modelo do agente filho → modelo do pai. O formato [`provedor/modelo#variante`](../crates/oc-tools/src/tools/subagent.rs#L66-L107) valida provedor, modelo de chat e variante no catálogo. Em uma retomada do mesmo agente, sem nova referência, não se força uma nova herança. Profundidade de filhos não é um teto de trabalhos simultâneos.
- A [resposta inicial](../crates/oc-tools/src/tools/subagent.rs#L259-L279) informa `running`, não sucesso. Em [`subagent_notice`](../crates/oc-core/src/job.rs#L988-L1022), um trabalho concluído com atividades pendentes pode gerar texto com `running` e metadado com `completed`. Os dois campos descrevem coisas distintas: o trabalho imediato e o conjunto pendente. Um painel que lê só um deles pode anunciar o fim cedo.
- **Critério para a próxima revisão:** acompanhar o mesmo filho até o resultado final e distinguir “turno entregue” de “sem tarefas pendentes”. Mostrar erro e cancelamento sem tratá-los como resposta vazia. Retomar pelo identificador da sessão em vez de criar outra para cada instrução.

### Tempo até o primeiro token, ferramentas e memória

1. **MCP.** A [montagem da sessão](../crates/oc-core/src/runner.rs#L725-L773) aguarda ativação de plugins e chama `mcp.flush()`. A janela de [2.000 ms](../crates/oc-mcp/src/manager.rs#L264-L266) conta a partir de cada tentativa de conexão e as [esperas são concorrentes](../crates/oc-mcp/src/manager.rs#L1350-L1396). Não multiplicar dois segundos pelo número de MCPs. Um servidor lento pode ficar fora do primeiro conjunto de ferramentas e entrar depois.
2. **Tamanho do pedido.** Em [`Registry::snapshot`](../crates/oc-tools/src/registry.rs#L168-L200), bloquear `execute` pode transformar ferramentas permitidas de Code Mode em ferramentas diretas. Menos comandos visíveis na interface não garantem menos tokens. Preservar as permissões e comparar, por perfil, ferramentas anunciadas, bytes de esquema e tokens reportados. Não flexibilizar acesso para economizar contexto.
3. **Cache.** O [pedido](../crates/oc-core/src/runner.rs#L1280-L1321) usa afinidade do pai, da origem do fork de sessão ou da própria sessão. A chave ajuda a roteá-lo; não é prova de acerto no cache do provedor. Em uma medição futura, separar a estimativa do prompt dos tokens em cache efetivamente reportados.
4. **Ciclo de vida.** [Esquecer a entrada local e encerrar uma localização](../crates/oc-backend/src/locations.rs#L434-L459) não são equivalentes. O [encerramento completo](../crates/oc-core/src/runner.rs#L493-L529) abrange observadores, transportes, MCPs e plugins. Medir PSS após a primeira abertura, após várias localizações e depois do fechamento normal em ambiente descartável. Não apagar caches ou encerrar serviços de produção para obter um número menor.

### Design do terminal

A [visão compacta de subagentes](../crates/oc-tui/src/mini/subagent_view.rs#L68-L149) reduz margens quando a largura útil cai abaixo de 56 colunas ou a altura fica abaixo de 12 linhas. A dica de navegação entre filhos pode desaparecer justamente numa tela estreita. Manter um contador curto, estado textual e indicação de próxima aba mesmo no modo compacto. No [painel](../crates/oc-tui/src/mini/panels.rs#L266-L291), o filtro de concluídos usa `completed` onde o rótulo é `concluído`; incluir os dois termos na busca e validar com e sem acento. São observações de código, não um teste visual.

O indicador de [tokens por segundo](../crates/oc-tui/src/ui/transcript.rs#L1479-L1495) inclui tokens de saída e raciocínio sobre o intervalo de streaming. Em geral não inclui a espera até o primeiro token; há tratamento próprio para mensagens antigas. A prévia oficial também mudou a apresentação dessa métrica. Para comparar agilidade, medir relógio externo até o primeiro quadro útil e até a conclusão, não fotografar dois rodapés.

### Segurança operacional e manutenção

- **Antes de migrar:** validar o pacote, manter o anterior e planejar a reversão do estado persistente, não só do ELF. A `.4` muda o esquema. Usar dados sintéticos para homologação; se um dia houver migração real, exigir cópia consistente e restauração testada antes da troca.
- **Manter opções experimentais desligadas por padrão.** O [registro da .4](UPGRADE-2.5.1.md#L389-L413) descreve restrição de origem para identidades por comando, escopo de segredos, escrita sem leitura do valor e filtragem de saídas. Para uma validação futura, usar apenas valores fictícios e conferir também logs, eventos, páginas de saída e retomada. Filtrar texto não equivale a proteger o armazenamento.
- **Entrega:** conferir as dependências fixadas contra avisos públicos antes da próxima release e manter a revisão do auxiliar separada da do executável principal. A [WebUI pode falhar sem impedir o build](../.github/workflows/release.yml#L51-L56); verificar o resultado desse job além do status geral. A matriz x64 merece um registro persistente da versão, variante, hash e presença da interface.
- **Documentação:** o [README](../README.md#L15-L19) ainda fala de uma `.1` em preparação. Para posição atual, priorizar tag, digest, [histórico de releases](https://github.com/Deivisan/opencode-rust-lts/releases) e [matriz PC](UPGRADE-2.5.1.md#L455-L466). Distinguir a versão upstream, a revisão Rodin e a variante da CPU no mesmo quadro.

## 5. Protocolo para fechar a comparação

**Proposta, não executada.** Necessita dos artefatos verificados e de autorização para cada fase que abra processos. Não baixar ou executar automaticamente ao ler este relatório.

1. **Isolar.** Usar os executáveis reais x86-64, sem aliases, lançadores de recuperação nem AppImage. Separar diretório de trabalho descartável, `HOME`, cache, dados, estado, configuração e runtime XDG por variante. Ambiente limpo sem credenciais, diretórios de projetos, sockets de produção, plugins ou rede externa. Verificar o par cliente-servidor da prévia: a documentação do release alerta para reutilização ou reinício de serviços em ambientes compartilhados.
2. **Inicialização mínima.** Comparar somente `<ocd> --version` e `<opencode-native> --version`. O [Rodin cria diretórios e inicializa log antes de emitir a versão](../crates/ocd/src/main.rs#L66-L118); o [cliente oficial retorna antes de instalar a telemetria do comando](https://github.com/anomalyco/opencode/blob/b1232dda957549f35ad31a5012b1f4ea25302f31/packages/cli-rs/crates/cli/src/main.rs#L34-L65). É uma diferença real de inicialização, não de processamento de agentes. Registrar uma primeira execução separada e seis pares aquecidos alternando AB/BA. Usar relógio monotônico e `wait4` do filho direto para pico de RSS. Informar retorno, mediana, mínimo, máximo e diferença relativa à referência. Não limpar o cache do kernel.
3. **Interface e servidor, em outra rodada.** Em laboratório sem conta, definir tamanho de terminal, conteúdo e número de sessões constantes. Registrar o primeiro quadro útil, a prontidão do servidor, o PSS da árvore após estabilização e o pico simultâneo. Separar cliente conectado a servidor já pronto de partida com servidor novo. Se um lado reutilizar o serviço do outro, descartar a rodada.
4. **Tarefa controlada.** Para separar custo do harness de custo do modelo, usar uma resposta sintética local idêntica, sem inferência externa, em rodada autorizada à parte. Registrar tempo até o primeiro evento, tempo total, erros, PSS após repetição e retorno ao patamar inicial. Para o PTY, comparar 0.6.0 e 0.6.1 com a mesma sequência de comandos sintéticos, contando descritores e threads após o término. Não atribuir ao daemon o consumo de outro processo.

### Ordem de decisão

| Prioridade | Próximo passo | Condição para avançar |
|---|---|---|
| 1 | Confirmar canal e variante; revisar dependências e PTY. | Artefatos rastreáveis, sem troca automática de origem e com plano de reversão. |
| 2 | Homologar `.4` genérico sem tocar na base real. | Modelo, retomada de subagentes, terminais, WebUI e persistência preservados. |
| 3 | Medir o cliente nativo e a variante v3 em comparações separadas. | Ganho maior que a variação entre rodadas, sem regressão funcional ou de memória. |
| 4 | Avaliar OpenCode Dev se o objetivo for gráfico. | Compatibilidade com o servidor escolhido e benefício na interface, medidos à parte. |

**Escopo efetivo:** revisão estática dos fluxos citados, metadados de releases e CI já executado, identificação de binários e leitura passiva de contadores. Não foi uma auditoria linha a linha de todos os módulos. Não houve compilação, instalação, atualização, execução de testes, nova sessão de agente no OpenCode ou reinício de serviços durante a revisão.
