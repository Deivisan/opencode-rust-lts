# 🌡️ Térmica, processos pesados e o protocolo do agente

Regra operacional do fork rodin: **antes de rodar qualquer coisa pesada local (build,
checkpoint de cargo, varredura de disco, script de benchmark), o agente mede a
temperatura e olha o que já está rodando.** O POCO X7 Pro não tem dissipação ativa —
um processo fora de controle esquenta o aparelho inteiro e compromete o dono.

Complementa `AGENTS.md` (§ Regras operacionais) e `docs/LTS-RODIN.md` (hardware).

## 1. Sensores (leitura real, 2026-12-10)

`/sys/class/thermal/thermal_zone*/`

| Zona | Tipo | Papel |
|---|---|---|
| `thermal_zone0` | `bms` | **Bateria — o sensor de referência do protocolo** |
| `thermal_zone10–13` | `cpu-little-core0..3` | núcleos A725 @2.1 GHz |
| `thermal_zone14–19` | `cpu-medium-core4-0..core6-1` | núcleos A725 @3.0 GHz |
| `thermal_zone20–21` | `cpu-big-core7-0..1` | núcleo A725 @3.25 GHz |
| `thermal_zone22–25` | `cpu-dsu0..3` | DSU/SLC |
| `thermal_zone26–29` | `soc-top0..3` | topo do SoC |
| `thermal_zone30+` | `soc-bot*` | base do SoC |
| `thermal_zone1–2` | `mtk-*-charger` | carregador (não usar) |

Leitura rápida:

```sh
cat /sys/class/thermal/thermal_zone0/temp          # bms em m°C (48400 = 48,4 °C)
for z in /sys/class/thermal/thermal_zone*/; do     # tudo, legível
  [ -r "$z/temp" ] && echo "$(cat $z/type): $(( $(cat $z/temp)/1000 ))°C"
done | sort
uptime                                             # load average
ps -eo pid,pcpu,etime,args --sort=-pcpu | head -10 # quem está comendo CPU
```

## 2. Limites (protocolo)

| Medida | Faixa OK | Atenção | Parar |
|---|---|---|---|
| **bms (`zone0`)** | 38–42 °C (repouso) | 42–55 °C | **> ~55 °C** |
| núcleos (little/medium/big) | 40–55 °C | 55–69 °C | ~70 °C+ |
| `soc-top` | 40–50 °C | 50–55 °C | > 55 °C |
| load average (8 núcleos) | < 8 | 8–12 | > 12 sustentado |
| swap usado | < 1 GB | 1–4 GB | > 4 GB com pressão de memória |

- **Checkpoint local só um crate por rajada** e só com bms < 45 °C.
- **`oc-core` nunca é checkpoint local** (ver `AGENTS.md`): só Actions.
- Se durante um build a bms cruzar ~50 °C ou os núcleos ~70 °C: parar, esperar
  esfriar, e se houver processo alheio pesado, identificar antes de continuar.

## 3. Processos pesados conhecidos do device (inventário)

Normais (não matar sem ordem do dono):

| Processo | O que é |
|---|---|
| `OpenCode-Rodin serve --service` | o host do dispositivo (HOST.md) |
| `opencode` (clientes TUI/run) | 27–35 MB cada, conectados ao serviço |
| `bun …/host.js` | plugin host do serviço (lazy) |
| `opencode-pty daemon` | daemon de terminais persistentes (lazy) |
| `openbot-headless` / `run.openbot.mobile` | OpenBot do dono (**pode ficar a 60%+ de CPU em uso ativo**) |
| `surfaceflinger`, `system_server`, `systemui` | Android — não tocar |
| `com.termux` | terminal do dono |
| `sshd-session: root@notty` | **o dono trabalha pelo PC via SSH** — nunca bloquear/matar |

Suspeitos de runaway (já vistos no device):

| Padrão | Por que é veneno |
|---|---|
| `du -sb /`, `du -sh /*` | varredura do filesystem inteiro do Android (I/O + CPU por minutos) |
| `find / -name …` | idem; em loop então, pior |
| loop `for …; do find; du; done` | o incidente de 2026-12-10 (abaixo) |

## 4. Incidente 2026-12-10 (registro)

- **Sintoma:** bms 50,8 °C (baseline 36–39), núcleos 67–72 °C, load **18,16** (8 núcleos).
- **Causa:** sessão SSH root do dono deixou rodando, por 37 min, um loop que fazia
  `find / -name "*.ko"` **e** `du -sb /` para cada uma de 3 partições — 6 varreduras
  completas do disco. O `du` estava a 92% de CPU.
- **Ação tomada:** identificado por `ps --sort=-pcpu`; morto **apenas o grupo do
  ofensor** (`kill -9 -PGID`); SSH preservado (`ssh` em si nunca se toca).
- **Resultado:** núcleos caíram ~15 °C em 45 s (72 → 56–57 °C); bms 50,8 → 48,4 °C;
  load caindo (média móvel).
- **Lição:** o agente **sempre** mede temperatura e `ps` antes de trabalho pesado —
  e nunca assume que a carga é só a dele.

## 5. Regras duras

1. **Antes de trabalho pesado local:** ler bms, núcleos, load e `ps` top. Registrar
   os números no relatório do batch.
2. **Não bloquear/matar SSH** (`sshd`, `sshd-session`, `ssh`). O dono opera o PC
   por ele.
3. **Matar só o processo/grupo ofensor**, nunca o container inteiro:
   `PGID=$(ps -o pgid= -p <pid>); kill -9 -$PGID`. Se o `kill` simples não pegar
   (shell bloqueado em filho), o grupo resolve.
4. **Documentar**: todo processo pesado morto entra no § Incidentes deste arquivo
   (data, comando, motivo, efeito) e no relatório do batch.
5. **`pkill -f` é proibido em padrão que possa casar com o próprio comando** —
   use o truque do bracket (`[d]u -sb`) ou mate por PID/PGID.
6. Processo do dono com CPU alta (ex.: `run.openbot.mobile` a 60–70% por horas) **não
   se mata**: reporta-se e pergunta-se.
7. Em dias quentes/sob carga, preferir o gate do Actions a qualquer build local.
