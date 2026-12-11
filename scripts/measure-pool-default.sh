#!/usr/bin/env bash
# Gate de medição do pool-default (M1, docs/UPGRADE-2.5.1.md §8).
#
# Mede, no device, o custo do serviço (`serve --service`) com um binário baseline e um
# candidato: tempo de startup até a porta HTTP responder e PSS em repouso depois de 60 s
# (com os MCPs do dono configurados). O critério do gate:
#   startup (mediana) <= baseline + 5%  E  PSS idle (mediana) <= baseline + 20 MB.
#
# Uso:
#   scripts/measure-pool-default.sh --baseline BIN --candidate BIN [--samples N] [--json OUT]
#
# O script instala cada binário em ~/.local/bin/OpenCode-Rodin (o symlink `opencode` já
# aponta para lá), reinicia o serviço e mede. Ao terminar, restaura o binário que estava
# instalado ao começar. Roda no device (Termux/Arch proot), fora do daemon.
set -euo pipefail

BIN_DIR="${HOME}/.local/bin"
TARGET="${BIN_DIR}/OpenCode-Rodin"
URL=""
SAMPLES=5
BASELINE=""
CANDIDATE=""
JSON_OUT=""

die() { echo "erro: $*" >&2; exit 1; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --baseline) BASELINE="${2:?}"; shift 2 ;;
    --candidate) CANDIDATE="${2:?}"; shift 2 ;;
    --samples) SAMPLES="${2:?}"; shift 2 ;;
    --json) JSON_OUT="${2:?}"; shift 2 ;;
    *) die "argumento desconhecido: $1" ;;
  esac
done

[[ -x "$BASELINE" ]] || die "baseline não executável: $BASELINE"
[[ -x "$CANDIDATE" ]] || die "candidato não executável: $CANDIDATE"
[[ "$SAMPLES" =~ ^[0-9]+$ && "$SAMPLES" -ge 1 ]] || die "--samples inválido"

current_url() { "$TARGET" service status 2>/dev/null | head -1; }

service_pid() {
  # O daemon do serviço (não o serve --stdio de uma sessão).
  pgrep -f 'OpenCode-Rodin serve --service' | head -1
}

pss_kb() {
  local pid="$1"
  awk '/^Pss:/{s+=$2} END{print s+0}' "/proc/${pid}/smaps_rollup" 2>/dev/null \
    || awk '/^Pss:/{s+=$2} END{print s+0}' "/proc/${pid}/smaps" 2>/dev/null \
    || echo 0
}

median() { sort -n | awk '{a[NR]=$1} END{ if (NR%2) print a[(NR+1)/2]; else print (a[NR/2]+a[NR/2+1])/2 }'; }

install_binary() {
  local src="$1"
  install -m755 "$src" "${TARGET}.measuring"
  mv -f "${TARGET}.measuring" "$TARGET"
}

# Uma amostra: reinicia o serviço e mede startup (ms) e PSS (kB) após 60 s de repouso.
measure_once() {
  "$TARGET" service restart >/dev/null 2>&1 || true
  local start_ns end_ns ms
  start_ns=$(date +%s%N)
  # `service restart` volta antes do listen; espera a porta responder.
  local waited=0
  until curl -s -o /dev/null --max-time 2 "$(current_url)/" 2>/dev/null; do
    waited=$((waited + 1))
    [[ $waited -gt 600 ]] && die "serviço não respondeu em 60 s"
    sleep 0.1
  done
  end_ns=$(date +%s%N)
  ms=$(( (end_ns - start_ns) / 1000000 ))
  sleep 60
  local pid pss
  pid=$(service_pid)
  [[ -n "$pid" ]] || die "daemon do serviço não encontrado"
  pss=$(pss_kb "$pid")
  echo "${ms} ${pss}"
}

measure_binary() {
  local label="$1" bin="$2"
  install_binary "$bin"
  "$TARGET" service restart >/dev/null 2>&1 || true
  sleep 2
  local i out ms pss
  local -a startups=() psses=()
  for ((i = 1; i <= SAMPLES; i++)); do
    out=$(measure_once)
    ms=${out%% *}; pss=${out##* }
    startups+=("$ms"); psses+=("$pss")
    echo "[$label] amostra $i/$SAMPLES: startup=${ms}ms pss=${pss}kB" >&2
  done
  local s_med p_med
  s_med=$(printf '%s\n' "${startups[@]}" | median)
  p_med=$(printf '%s\n' "${psses[@]}" | median)
  echo "$s_med $p_med"
}

ORIGINAL_STATE="none"
if [[ -x "$TARGET" ]]; then
  ORIGINAL="${TARGET}.before-measure"
  cp -p "$TARGET" "$ORIGINAL"
  ORIGINAL_STATE="$ORIGINAL"
fi
restore() {
  if [[ "$ORIGINAL_STATE" != "none" ]]; then
    mv -f "$ORIGINAL_STATE" "$TARGET" 2>/dev/null || true
    "$TARGET" service restart >/dev/null 2>&1 || true
  fi
}
trap restore EXIT

echo "== baseline ==" >&2
base=$(measure_binary baseline "$BASELINE")
echo "== candidato ==" >&2
cand=$(measure_binary candidate "$CANDIDATE")

b_ms=${base%% *}; b_pss=${base##* }
c_ms=${cand%% *}; c_pss=${cand##* }

verdict() { awk -v base="$1" -v cand="$2" -v kind="$3" 'BEGIN{
  if (kind=="ms") limit=base*1.05; else limit=base+20480;
  printf "%s %.0f <= %.0f: %s\n", kind, cand, limit, (cand<=limit?"PASS":"FAIL");
}'; }

result() { verdict "$1" "$2" "$3"; }
echo
echo "startup: baseline=${b_ms}ms candidato=${c_ms}ms"
result "$b_ms" "$c_ms" ms
echo "pss_idle: baseline=$((b_pss/1024))MB candidato=$((c_pss/1024))MB"
result "$b_pss" "$c_pss" kb
startup_ok=$(verdict "$b_ms" "$c_ms" ms | grep -c PASS || true)
pss_ok=$(verdict "$b_pss" "$c_pss" kb | grep -c PASS || true)

if [[ -n "$JSON_OUT" ]]; then
  cat >"$JSON_OUT" <<EOF
{"baseline":{"startup_ms":$b_ms,"pss_kb":$b_pss},"candidate":{"startup_ms":$c_ms,"pss_kb":$c_pss},"samples":$SAMPLES,"limits":{"startup_pct":5,"pss_extra_mb":20},"startup_pass":$([[ $startup_ok -gt 0 ]] && echo true || echo false),"pss_pass":$([[ $pss_ok -gt 0 ]] && echo true || echo false)}
EOF
fi

[[ $startup_ok -gt 0 && $pss_ok -gt 0 ]]
