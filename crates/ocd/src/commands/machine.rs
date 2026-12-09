//! `machine add|list|remove|update` (2.4.1 `cli/src/commands/handlers/machine/*.ts`, `update` from 2.4.5): pairs
//! remote machines with the server through its `experimental.machine.*` routes, and updates their workers.
//!
//! With the `machines` flag on, ocd's server pairs machines and serves their links over WebSockets (iroh is not
//! ported, so join strings carry URLs only); with it off, as in a release build, every command ends with the
//! "disabled on this server" message.

use oc_util::Global;
use serde_json::{Value, json};

use crate::cli::parse::Input;
use crate::client::{Client, ClientError, Req};
use crate::connection::{self, Args};
use crate::service::ServiceConfig;
use crate::term::{EOL, write_stderr, write_stdout};

/// `MACHINE_LINK_PATH`
pub const MACHINE_LINK_PATH: &str = "/api/experimental/machine/link";

/// What a failing handler step gives `reportMachineError`: a client error keeps the server's decoded body.
#[derive(Debug)]
pub enum Failure {
    Client(ClientError),
    Other(String),
}

impl From<ClientError> for Failure {
    fn from(e: ClientError) -> Self {
        Failure::Client(e)
    }
}

impl From<anyhow::Error> for Failure {
    fn from(e: anyhow::Error) -> Self {
        match e.downcast::<ClientError>() {
            Ok(c) => Failure::Client(c),
            Err(e) => Failure::Other(e.to_string()),
        }
    }
}

/// `ensureMachineClient`: a machine needs a server that keeps running, so a private standalone server is refused,
/// and so is a disabled background service unless `--server` names another server.
async fn ensure_client(global: &Global) -> Result<(connection::Resolved, Client), Failure> {
    let settings = crate::cli::settings();
    if settings.standalone.unwrap_or(false) {
        return Err(Failure::Other(
            "--standalone inicia um servidor só para este comando; uma máquina precisa de um que continue rodando.".into(),
        ));
    }
    if settings.server.is_none() && ServiceConfig::new(global).read()?.disabled == Some(true) {
        return Err(Failure::Other(
            "Gerenciar máquinas exige o serviço em segundo plano; rode `OpenCode-Rodin service unset disabled` primeiro.".into(),
        ));
    }
    let server = connection::resolve(global, Args::default()).await?;
    let client = server.client();
    Ok((server, client))
}

/// `serverURLs(client, url)`: the `--url` given, else the server's own URLs.
async fn server_urls(client: &Client, url: Option<String>) -> Result<Vec<String>, Failure> {
    if let Some(url) = url {
        return Ok(vec![url]);
    }
    // `Effect.tryPromise` without a `catch`: the failure is an `UnknownError` with Effect's own message.
    let info = client
        .call("server.info", Req::new())
        .await
        .map_err(|_| Failure::Other("Ocorreu um erro em Effect.tryPromise".into()))?;
    Ok(info
        .get("urls")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|u| u.as_str().map(String::from)).collect())
        .unwrap_or_default())
}

pub async fn add(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let name = input.str("name").unwrap_or_default();
    let run = async {
        let (_server, client) = ensure_client(global).await?;
        let urls = server_urls(&client, input.str("url")).await?;
        let reach = machine_reach(&urls);
        let mut body = json!({ "name": name, "reach": reach });
        if input.flag("replace") {
            body["replace"] = Value::Bool(true);
        }
        let invited = client.call("experimental.machine.add", Req::new().body(body)).await?;
        let data = invited.get("data").cloned().unwrap_or(Value::Null);
        // A server from before this field existed returns none; show what was sent.
        let shown = data.get("reach").and_then(Value::as_array).cloned().unwrap_or(reach);
        write_stdout(&format_machine_add(&AddOutput {
            name: data.get("name").and_then(Value::as_str).unwrap_or_default(),
            join: data.get("join").and_then(Value::as_str).unwrap_or_default(),
            expires: data.get("expires").and_then(Value::as_f64).unwrap_or(0.0) as i64,
            reach: &shown,
            tty: crate::term::stdout_is_tty(),
            now: None,
        }));
        Ok::<(), Failure>(())
    };
    Ok(run.await.map_or_else(|e| report_machine_error(&e, Some(&name)), |()| 0))
}

pub async fn list(global: &Global, _input: &Input) -> anyhow::Result<i32> {
    let run = async {
        let (_server, client) = ensure_client(global).await?;
        let machines = client.call("experimental.machine.list", Req::new()).await?;
        let machines = machines.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
        write_stdout(&format!("{}{EOL}", format_machine_list(&machines)));
        Ok::<(), Failure>(())
    };
    Ok(run.await.map_or_else(|e| report_machine_error(&e, None), |()| 0))
}

pub async fn remove(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let name = input.str("name").unwrap_or_default();
    let run = async {
        let (_server, client) = ensure_client(global).await?;
        client.call("experimental.machine.remove", Req::new().path("name", name.clone())).await?;
        write_stdout(&format!("Máquina {name} removida.{EOL}"));
        Ok::<(), Failure>(())
    };
    Ok(run.await.map_or_else(|e| report_machine_error(&e, Some(&name)), |()| 0))
}

/// How many machines `--all` asks at once.
const UPDATE_CONCURRENCY: usize = 4;
/// How `--wait` polls the machine list: every two seconds, for at most 90.
const UPDATE_WAIT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
const UPDATE_WAIT_ATTEMPTS: u32 = 45;

/// `machine update` (2.4.5 `handlers/machine/update.ts`): asks each targeted machine's worker to update, prints each
/// answer, and with `--wait` polls the machine list until every machine that is not already up to date is online on
/// its new version. Exits 1 when any of them failed.
pub async fn update(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let name = input.str("name");
    let run = async {
        let (_server, client) = ensure_client(global).await?;
        let mut out = |line: String| write_stdout(&format!("{line}{EOL}"));
        let mut err = |line: String| write_stderr(&format!("{line}{EOL}"));
        let options = UpdateOptions {
            name: name.clone(),
            all: input.flag("all"),
            to: input.str("to"),
            force: input.flag("force"),
            wait: input.flag("wait"),
        };
        run_machine_update(&client, &options, &mut out, &mut err, UPDATE_WAIT_INTERVAL, UPDATE_WAIT_ATTEMPTS).await
    };
    Ok(match run.await {
        Ok(failed) => i32::from(failed),
        Err(e) => report_machine_error(&e, name.as_deref()),
    })
}

/// The input of `machine update`.
#[derive(Debug, Clone, Default)]
pub struct UpdateOptions {
    pub name: Option<String>,
    pub all: bool,
    pub to: Option<String>,
    pub force: bool,
    pub wait: bool,
}

/// `runMachineUpdate(client, input, output, wait)`: whether any machine failed.
pub async fn run_machine_update(
    client: &Client,
    input: &UpdateOptions,
    stdout: &mut dyn FnMut(String),
    stderr: &mut dyn FnMut(String),
    interval: std::time::Duration,
    attempts: u32,
) -> Result<bool, Failure> {
    use futures::StreamExt;
    let targets = select_machines(client, input, stdout).await?;
    let mut body = json!({ "mode": if input.force { "force" } else { "drain" } });
    if let Some(to) = &input.to {
        body["version"] = Value::String(to.clone());
    }
    // Each answer is printed as it arrives; the results keep the targets' order.
    let mut answers = futures::stream::iter(targets.iter().cloned().enumerate().map(|(index, name)| {
        let body = body.clone();
        async move {
            let result = client.call("experimental.machine.update", Req::new().path("name", name.clone()).body(body)).await;
            (index, name, result)
        }
    }))
    .buffer_unordered(UPDATE_CONCURRENCY);
    let mut updated: Vec<(usize, Value)> = Vec::new();
    while let Some((index, name, result)) = answers.next().await {
        match result {
            Ok(value) => {
                let data = value.get("data").cloned().unwrap_or(value);
                stdout(format_machine_update(&data));
                updated.push((index, data));
            }
            Err(error) => stderr(format_machine_update_error(&Failure::Client(error), Some(&name))),
        }
    }
    drop(answers);
    updated.sort_by_key(|(index, _)| *index);
    let updated: Vec<Value> = updated.into_iter().map(|(_, data)| data).collect();
    let failed = updated.len() < targets.len();
    if !input.wait {
        return Ok(failed);
    }
    let pending: Vec<(String, String)> = updated
        .iter()
        .filter(|r| str_field(r, "state") != Some("up-to-date"))
        .map(|r| (str_field(r, "machine").unwrap_or_default().to_string(), str_field(r, "version").unwrap_or_default().to_string()))
        .collect();
    Ok(reconnect(client, pending, stdout, stderr, interval, attempts).await? || failed)
}

/// `select`: the one machine named, or with `--all` every online one, noting each one left out and why.
async fn select_machines(client: &Client, input: &UpdateOptions, stdout: &mut dyn FnMut(String)) -> Result<Vec<String>, Failure> {
    if input.name.is_some() && input.all {
        return Err(Failure::Other("Informe um nome de máquina ou --all, não ambos.".into()));
    }
    if let Some(name) = &input.name {
        return Ok(vec![name.clone()]);
    }
    if !input.all {
        return Err(Failure::Other("Informe um nome de máquina, ou --all para atualizar todas as máquinas online.".into()));
    }
    let machines = machine_list(client).await?;
    let online = |m: &Value| m.get("status").and_then(|s| str_field(s, "type")) == Some("online");
    for machine in machines.iter().filter(|m| !online(m)) {
        let status = machine.get("status").cloned().unwrap_or(Value::Null);
        stdout(format!("Pulando {}: {}.", js_template(machine.get("id")), skip_reason(&status)));
    }
    let names: Vec<String> = machines.iter().filter(|m| online(m)).map(|m| js_template(m.get("id"))).collect();
    if names.is_empty() {
        stdout("Nenhuma máquina online para atualizar.".into());
    }
    Ok(names)
}

async fn machine_list(client: &Client) -> Result<Vec<Value>, Failure> {
    let machines = client.call("experimental.machine.list", Req::new()).await?;
    Ok(machines.get("data").and_then(Value::as_array).cloned().unwrap_or_default())
}

fn skip_reason(status: &Value) -> String {
    if str_field(status, "type") == Some("incompatible") {
        return format!("incompatível, {}", format_machine_details(status).unwrap_or_else(|| "undefined".into()));
    }
    js_template(status.get("type"))
}

/// `reconnect`: polls until each pending machine is online on its version, or came back incompatible. Whether any
/// came back incompatible or did not come back in time.
async fn reconnect(
    client: &Client,
    mut pending: Vec<(String, String)>,
    stdout: &mut dyn FnMut(String),
    stderr: &mut dyn FnMut(String),
    interval: std::time::Duration,
    attempts: u32,
) -> Result<bool, Failure> {
    let mut refused = false;
    let mut last: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    let mut attempt = 0;
    while attempt < attempts && !pending.is_empty() {
        if attempt > 0 {
            tokio::time::sleep(interval).await;
        }
        attempt += 1;
        for machine in machine_list(client).await? {
            let id = js_template(machine.get("id"));
            let Some(index) = pending.iter().position(|(name, _)| *name == id) else { continue };
            let version = pending[index].1.clone();
            let status = machine.get("status").cloned().unwrap_or(Value::Null);
            last.insert(id.clone(), status.clone());
            if str_field(&status, "type") == Some("online") && str_field(&status, "version") == Some(version.as_str()) {
                stdout(format!("{id} está online no worker {version}."));
                pending.remove(index);
                continue;
            }
            if str_field(&status, "type") != Some("incompatible") {
                continue;
            }
            stderr(format!("{id} voltou incompatível: {}.", format_machine_details(&status).unwrap_or_else(|| "undefined".into())));
            refused = true;
            pending.remove(index);
        }
    }
    let seconds = js_round(interval.as_secs_f64() * attempts as f64);
    for (name, version) in &pending {
        stderr(format!(
            "Tempo esgotado após {}s aguardando {name} voltar no worker {version}{}.",
            js_number(seconds),
            describe_now(last.get(name))
        ));
    }
    Ok(refused || !pending.is_empty())
}

/// `describeNow(status)`
fn describe_now(status: Option<&Value>) -> String {
    let Some(status) = status else { return String::new() };
    if str_field(status, "type") == Some("online") {
        return match str_field(status, "version").filter(|v| !v.is_empty()) {
            Some(version) => format!("; está rodando {version}"),
            None => "; está online".into(),
        };
    }
    format!("; está {}", js_template(status.get("type")))
}

/// `plural(count, noun)`
fn plural(count: &Value, noun: &str) -> String {
    let n = count.as_f64().unwrap_or(0.0);
    format!("{} {noun}{}", js_number(n), if n == 1.0 { "" } else { "s" })
}

/// `formatMachineUpdate(result)`
pub fn format_machine_update(result: &Value) -> String {
    let machine = js_template(result.get("machine"));
    let version = js_template(result.get("version"));
    let zero = json!(0);
    let count = |key: &str| result.get(key).filter(|v| !v.is_null()).unwrap_or(&zero).clone();
    match str_field(result, "state") {
        Some("up-to-date") => format!("{machine} já roda o worker {version}."),
        Some("downloading") => format!("{machine} está baixando o worker {version}."),
        Some("draining") => format!(
            "{machine} tem o worker {version} pronto e reinicia quando {} e {} terminarem.",
            format!("{} em execução", plural(&count("runningProcesses"), "comando")),
            format!("{} de porta", plural(&count("activeForwards"), "encaminhamento"))
        ),
        Some("restarting") => format!("{machine} está reiniciando no worker {version}."),
        _ => "undefined".into(),
    }
}

/// `formatMachineUpdateError(error, name)`: the server words refusals, offline machines and invalid versions itself;
/// the rest read as any machine error.
pub fn format_machine_update_error(error: &Failure, name: Option<&str>) -> String {
    if let Failure::Client(e) = error {
        let body = e.body();
        let tag = body.and_then(|b| str_field(b, "_tag"));
        let message = || body.and_then(|b| str_field(b, "message")).unwrap_or_default().to_string();
        match tag {
            Some("ConflictError") | Some("ServiceUnavailableError") => return message(),
            Some("InvalidRequestError") if body.and_then(|b| str_field(b, "kind")) == Some("invalid_version") => return message(),
            _ => {}
        }
    }
    format_machine_error(error, name)
}

/// `isLoopback(hostname)` (`services/service-urls.ts`), on a WHATWG hostname (IPv6 in brackets).
/// `isLoopback` (2.4.5, #67420): a trailing dot is ignored, bare `::1` counts, and `127.` only as an IPv4 address.
pub fn is_loopback(hostname: &str) -> bool {
    let normalized = hostname.strip_suffix('.').unwrap_or(hostname);
    if normalized == "localhost" || normalized.ends_with(".localhost") || normalized == "::1" || normalized == "[::1]" {
        return true;
    }
    normalized.parse::<std::net::Ipv4Addr>().is_ok() && normalized.starts_with("127.")
}

/// `new URL(raw).hostname`
fn hostname(url: &url::Url) -> Option<String> {
    let host = url.host_str()?;
    Some(match url.host() {
        Some(url::Host::Ipv6(_)) => format!("[{}]", host.trim_start_matches('[').trim_end_matches(']')),
        _ => host.to_string(),
    })
}

/// `machineReach(urls)`: each server URL as the link's WebSocket address (`https` → `wss`, anything else → `ws`),
/// addresses other computers can reach first and loopback ones last, without duplicates.
pub fn machine_reach(urls: &[String]) -> Vec<Value> {
    let parsed: Vec<(String, bool)> = urls
        .iter()
        .filter_map(|raw| {
            let mut url = url::Url::parse(raw).ok()?.join(MACHINE_LINK_PATH).ok()?;
            let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
            url.set_scheme(scheme).ok()?;
            let loopback = hostname(&url).is_some_and(|h| is_loopback(&h));
            Some((url.to_string(), loopback))
        })
        .collect();
    let mut seen = std::collections::HashSet::new();
    parsed
        .iter()
        .filter(|(_, loopback)| !loopback)
        .chain(parsed.iter().filter(|(_, loopback)| *loopback))
        .filter(|(href, _)| seen.insert(href.clone()))
        .map(|(href, _)| json!({ "type": "url", "url": href }))
        .collect()
}

/// The input of `formatMachineAdd`.
pub struct AddOutput<'a> {
    pub name: &'a str,
    pub join: &'a str,
    /// Epoch milliseconds.
    pub expires: i64,
    pub reach: &'a [Value],
    pub tty: bool,
    pub now: Option<i64>,
}

fn is_iroh(entry: &Value) -> bool {
    entry.get("type").and_then(Value::as_str) == Some("iroh")
}

/// `formatMachineAdd`: only the join string when stdout is not a terminal (so it can be piped), else the details.
pub fn format_machine_add(input: &AddOutput) -> String {
    if !input.tty {
        return format!("{}{EOL}", input.join);
    }
    let url_of = |entry: &Value| entry.get("url").and_then(Value::as_str).unwrap_or_default().to_string();
    let addresses: Vec<String> = if input.reach.is_empty() {
        vec!["  (nenhum)".into()]
    } else {
        input.reach.iter().map(|entry| format!("  {}", if is_iroh(entry) { "iroh".into() } else { url_of(entry) })).collect()
    };
    let reachable = |entry: &Value| {
        entry.get("type").and_then(Value::as_str) == Some("url")
            && url::Url::parse(&url_of(entry)).ok().and_then(|u| hostname(&u)).is_some_and(|h| !is_loopback(&h))
    };
    let access = if input.reach.iter().any(is_iroh) {
        "Funciona de qualquer rede."
    } else if input.reach.iter().any(reachable) {
        "Funciona de computadores que conseguem alcançar um destes endereços."
    } else {
        "Só funciona neste computador. Passe --url com um endereço que outros computadores conseguem alcançar."
    };
    let mut lines = vec![
        format!("Máquina: {}", input.name),
        format_expiry(input.expires, input.now.unwrap_or_else(|| chrono::Utc::now().timestamp_millis())),
        String::new(),
        input.join.to_string(),
        String::new(),
        access.to_string(),
        "Endereços:".to_string(),
    ];
    lines.extend(addresses);
    format!("{}{EOL}", lines.join(EOL))
}

/// `formatExpiry`: minutes left, rounded, and the local time (`toLocaleTimeString([], {hour: "2-digit",
/// minute: "2-digit"})` in Bun's en-US default locale: `01:05 PM`).
fn format_expiry(expires: i64, now: i64) -> String {
    use chrono::{Local, TimeZone, Timelike};
    let remaining = (expires - now).max(0);
    let minutes = js_round(remaining as f64 / 60_000.0) as i64;
    let at = match Local.timestamp_millis_opt(expires).single() {
        Some(t) => {
            let (pm, h12) = t.hour12();
            format!("{h12:02}:{:02} {}", t.minute(), if pm { "PM" } else { "AM" })
        }
        None => "Data inválida".into(),
    };
    if minutes == 0 {
        return format!("Expira em menos de um minuto (às {at}).");
    }
    format!("Expira em {minutes} {} (às {at}).", if minutes == 1 { "minuto" } else { "minutos" })
}

/// `Math.round`
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// `String(n)` for the numbers `formatMachineList` prints.
fn js_number(n: f64) -> String {
    if n.is_nan() {
        "NaN".into()
    } else if n.is_infinite() {
        if n > 0.0 { "Infinity".into() } else { "-Infinity".into() }
    } else if n == n.trunc() && n.abs() < 1e21 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// `String.prototype.padEnd` (UTF-16 length).
fn pad_end(s: &str, width: usize) -> String {
    let len = s.encode_utf16().count();
    format!("{s}{}", " ".repeat(width.saturating_sub(len)))
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// A JS value's string form for a template literal (`${value}`): numbers as JS prints them.
fn js_template(v: Option<&Value>) -> String {
    match v {
        Some(Value::Number(n)) => js_number(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Null) => "null".into(),
        Some(other) => other.to_string(),
        None => "undefined".into(),
    }
}

/// JS truthiness.
fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// `formatMachineDetails` (2.4.5): an online machine's platform, its worker's version (`v0.2.0`) and, when known, how
/// it is connected (`iroh direct 82ms`); for an incompatible one, what to update.
fn format_machine_details(status: &Value) -> Option<String> {
    match str_field(status, "type") {
        Some("online") => {
            let connection = status.get("connection").filter(|c| c.is_object());
            let carrier = connection.map(|c| {
                let route = (str_field(c, "type") == Some("iroh")).then(|| c.get("route")).flatten().filter(|r| r.is_object());
                let rtt = route.map(|r| match r.get("rtt") {
                    Some(Value::Number(n)) => format!("{}ms", js_number(js_round(n.as_f64().unwrap_or(f64::NAN)))),
                    // `Math.round(null)`
                    Some(Value::Null) => "0ms".into(),
                    Some(Value::String(s)) => format!("{}ms", js_number(js_round(s.trim().parse().unwrap_or(f64::NAN)))),
                    _ => "NaNms".into(),
                });
                [str_field(c, "type").map(String::from), route.and_then(|r| str_field(r, "path")).map(String::from), rtt]
                    .into_iter()
                    .flatten()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            });
            let platform = format!("{}/{}", js_template(status.get("os")), js_template(status.get("arch")));
            // 2.4.5: the worker's version, when it reported one.
            let version = status.get("version").filter(|v| is_truthy(v)).map(|v| format!("v{}", js_template(Some(v))));
            Some([Some(platform), version, carrier].into_iter().flatten().collect::<Vec<_>>().join("  "))
        }
        Some("incompatible") => {
            let reason = status.get("reason").cloned().unwrap_or(Value::Null);
            if str_field(&reason, "type") == Some("protocol-error") {
                return Some("o worker enviou uma primeira mensagem que este servidor não consegue ler; atualize o opencode-worker naquela máquina".into());
            }
            let number = |key: &str| reason.get(key).and_then(Value::as_f64).unwrap_or(f64::NAN);
            let update = if number("worker") < number("server") {
                "atualize o opencode-worker naquela máquina"
            } else {
                "atualize o OpenCode neste servidor"
            };
            Some(format!(
                "o worker fala o protocolo {}, este servidor precisa de {}; {update}",
                js_template(reason.get("worker")),
                js_template(reason.get("server"))
            ))
        }
        _ => None,
    }
}

/// `formatMachineList` (2.4.3): one aligned row per machine — name, status (`unpaired`, `offline`, `online`,
/// `incompatible`), then the details of an online or incompatible machine.
pub fn format_machine_list(machines: &[Value]) -> String {
    if machines.is_empty() {
        return "Nenhuma máquina adicionada.".into();
    }
    let id = |m: &Value| str_field(m, "id").unwrap_or_default().to_string();
    let status = |m: &Value| m.get("status").cloned().unwrap_or(Value::Null);
    let kind = |m: &Value| js_template(status(m).get("type"));
    let width = |f: &dyn Fn(&Value) -> String| machines.iter().map(|m| f(m).encode_utf16().count()).max().unwrap_or(0);
    let name_width = width(&id);
    let status_width = width(&kind);
    machines
        .iter()
        .map(|machine| {
            let name = pad_end(&id(machine), name_width);
            match format_machine_details(&status(machine)).filter(|d| !d.is_empty()) {
                None => format!("{name}  {}", kind(machine)),
                Some(details) => format!("{name}  {}  {details}", pad_end(&kind(machine), status_width)),
            }
        })
        .collect::<Vec<_>>()
        .join(EOL)
}

/// `formatMachineError` on a server error body (`_tag`, `message`, ...); `message` is `errorMessage(error)`.
pub fn format_error_body(body: Option<&Value>, message: &str, name: Option<&str>) -> String {
    let tag = body.and_then(|b| str_field(b, "_tag"));
    let quoted = |s: &str| serde_json::to_string(s).unwrap_or_default();
    match tag {
        Some("ForbiddenError") => {
            "Máquinas são experimentais e estão desativadas neste servidor. Ative com OPENCODE_FLAGS=machines ou experimental.machines: true na sua configuração.".into()
        }
        Some("InvalidRequestError") if body.and_then(|b| str_field(b, "kind")) == Some("invalid_name") => {
            let label = name.map(quoted).unwrap_or_else(|| "Esse nome".into());
            format!(
                "{label} não é um nome de máquina válido. Use letras minúsculas, dígitos e hífens, começando com uma letra, de 2 a 63 caracteres, e não \"local\"."
            )
        }
        Some("MachineNotFoundError") => {
            let machine = name.or_else(|| body.and_then(|b| str_field(b, "machine"))).unwrap_or_default();
            format!("Nenhuma máquina chamada {}.", quoted(machine))
        }
        Some("ConflictError") => {
            let label = match name.or_else(|| body.and_then(|b| str_field(b, "resource"))) {
                Some(target) => format!("Máquina {}", quoted(target)),
                None => "Esta máquina".into(),
            };
            format!(
                "{label} já está pareada. Passe --replace para emitir uma nova string de entrada; quando o novo computador entrar, o que está pareado agora não conseguirá mais conectar."
            )
        }
        _ => message.to_string(),
    }
}

/// `formatMachineError(error, name)`
pub fn format_machine_error(error: &Failure, name: Option<&str>) -> String {
    match error {
        Failure::Client(e) => format_error_body(e.body(), &e.to_string(), name),
        Failure::Other(message) => format_error_body(None, message, name),
    }
}

/// `reportMachineError`: the message on stderr, exit code 1.
fn report_machine_error(error: &Failure, name: Option<&str>) -> i32 {
    write_stderr(&format!("{}{EOL}", format_machine_error(error, name)));
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn reach_urls(reach: &[Value]) -> Vec<String> {
        reach.iter().map(|r| r["url"].as_str().unwrap().to_string()).collect()
    }

    // machine.test.ts (2.4.5): "classifies $hostname as loopback: $loopback"
    #[test]
    fn classifies_loopback_hostnames() {
        for (hostname, loopback) in [
            ("localhost", true),
            ("localhost.", true),
            ("api.localhost.", true),
            ("127.0.0.1", true),
            ("127.example.com", false),
            ("::1", true),
            ("[::1]", true),
            ("example.com", false),
        ] {
            assert_eq!(is_loopback(hostname), loopback, "{hostname}");
        }
    }

    #[test]
    fn reach_puts_reachable_addresses_first_and_loopback_last_converting_to_websockets() {
        let reach = machine_reach(&urls(&[
            "http://127.0.0.1:4096",
            "http://localhost:4096",
            "http://10.0.0.8:4096",
            "https://example.com",
            "http://[::1]:4096",
            "https://example.com/",
            "https://gpu.example.com:8443",
        ]));
        assert!(reach.iter().all(|r| r["type"] == "url"));
        assert_eq!(
            reach_urls(&reach),
            [
                "ws://10.0.0.8:4096/api/experimental/machine/link",
                "wss://example.com/api/experimental/machine/link",
                "wss://gpu.example.com:8443/api/experimental/machine/link",
                "ws://127.0.0.1:4096/api/experimental/machine/link",
                "ws://localhost:4096/api/experimental/machine/link",
                "ws://[::1]:4096/api/experimental/machine/link",
            ]
        );
    }

    #[test]
    fn url_replaces_the_server_urls_with_that_single_validated_address() {
        let parse = |v: &str| crate::cli::parse::parse_server_url(v);
        let override_url = parse("https://override.example.com:8443/").unwrap();
        assert_eq!(override_url, "https://override.example.com:8443");
        assert_eq!(reach_urls(&machine_reach(&[override_url])), ["wss://override.example.com:8443/api/experimental/machine/link"]);
        assert_eq!(
            reach_urls(&machine_reach(&urls(&["http://127.0.0.1:4096", "https://example.com"]))),
            ["wss://example.com/api/experimental/machine/link", "ws://127.0.0.1:4096/api/experimental/machine/link"]
        );
        assert!(parse("ftp://example.com").is_err());
        assert!(parse("https://user:pass@example.com").is_err());
        assert!(parse("https://example.com?a=1").is_err());
    }

    fn add(reach: &[Value], tty: bool, expires: i64, now: i64) -> String {
        format_machine_add(&AddOutput { name: "gpu", join: "ocjoin_example", expires, reach, tty, now: Some(now) })
    }

    #[test]
    fn add_prints_only_the_join_string_off_a_terminal_and_details_on_one() {
        let reach = [json!({ "type": "url", "url": "wss://example.com/api/experimental/machine/link" })];
        let now = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 1, 1, 12, 0, 0).unwrap().timestamp_millis();
        let expires = now + 5 * 60_000;
        assert_eq!(add(&reach, false, expires, now), format!("ocjoin_example{EOL}"));
        let tty = add(&reach, true, expires, now);
        let lines: Vec<&str> = tty.trim_end().split(EOL).collect();
        assert_eq!(lines[0], "Máquina: gpu");
        assert!(lines[1].contains("Expira em 5 minutos"), "{}", lines[1]);
        assert!(lines.contains(&"ocjoin_example"));
        assert!(lines.contains(&"  wss://example.com/api/experimental/machine/link"));
        assert!(lines.contains(&"Funciona de computadores que conseguem alcançar um destes endereços."));
    }

    #[test]
    fn add_explains_the_invite_reach() {
        let cases = [
            (vec![json!({ "type": "url", "url": "ws://localhost:4096" }), json!({ "type": "iroh" })], "Funciona de qualquer rede."),
            (vec![json!({ "type": "url", "url": "wss://example.com" })], "Funciona de computadores que conseguem alcançar um destes endereços."),
            (
                ["localhost", "127.0.0.1", "[::1]"].iter().map(|h| json!({ "type": "url", "url": format!("ws://{h}:4096") })).collect(),
                "Só funciona neste computador. Passe --url com um endereço que outros computadores conseguem alcançar.",
            ),
        ];
        for (reach, sentence) in cases {
            let output = add(&reach, true, 300_000, 0);
            assert!(output.contains(&format!("{sentence}{EOL}Endereços:{EOL}")), "{output}");
            for entry in &reach {
                let shown = if is_iroh(entry) { "iroh".to_string() } else { entry["url"].as_str().unwrap().to_string() };
                assert!(output.contains(&format!("  {shown}{EOL}")), "{output}");
            }
            assert_eq!(add(&reach, false, 300_000, 0), format!("ocjoin_example{EOL}"));
        }
        assert!(add(&[], true, 300_000, 0).ends_with(&format!("Endereços:{EOL}  (nenhum){EOL}")));
    }

    #[test]
    fn expiry_rounds_minutes_and_shows_the_local_time() {
        use chrono::TimeZone;
        let expires = chrono::Local.with_ymd_and_hms(2026, 1, 1, 13, 5, 0).unwrap().timestamp_millis();
        assert_eq!(format_expiry(expires, expires - 5 * 60_000), "Expira em 5 minutos (às 01:05 PM).");
        assert_eq!(format_expiry(expires, expires - 90_000), "Expira em 2 minutos (às 01:05 PM).");
        assert_eq!(format_expiry(expires, expires - 60_000), "Expira em 1 minuto (às 01:05 PM).");
        assert_eq!(format_expiry(expires, expires - 29_000), "Expira em menos de um minuto (às 01:05 PM).");
        assert_eq!(format_expiry(expires, expires + 1), "Expira em menos de um minuto (às 01:05 PM).");
        let midnight = chrono::Local.with_ymd_and_hms(2026, 1, 1, 0, 7, 0).unwrap().timestamp_millis();
        assert_eq!(format_expiry(midnight, midnight), "Expira em menos de um minuto (às 12:07 AM).");
    }

    /// `machine.test.ts` (2.4.3) "prints connection".
    #[test]
    fn list_prints_the_connection() {
        let cases = [
            (json!({ "type": "websocket" }), "websocket"),
            (json!({ "type": "iroh" }), "iroh"),
            (json!({ "type": "iroh", "route": { "path": "direct", "rtt": 81.6 } }), "iroh direct 82ms"),
            (json!({ "type": "iroh", "route": { "path": "relayed", "rtt": 123 } }), "iroh relayed 123ms"),
            (json!({ "type": "iroh", "route": { "path": "direct", "rtt": 0 } }), "iroh direct 0ms"),
        ];
        for (connection, label) in cases {
            let online = json!({ "id": "gpu", "status": { "type": "online", "os": "linux", "arch": "x64", "connection": connection } });
            assert_eq!(format_machine_list(&[online]), format!("gpu  online  linux/x64  {label}"));
        }
    }

    /// `machine.test.ts` (2.4.3) "formats empty and populated machine lists".
    #[test]
    fn list_formats_empty_and_populated_lists() {
        assert_eq!(format_machine_list(&[]), "Nenhuma máquina adicionada.");
        assert_eq!(
            format_machine_list(&[
                json!({ "id": "gpu", "status": { "type": "online", "os": "linux", "arch": "x64" } }),
                json!({ "id": "laptop", "status": { "type": "offline" } }),
                json!({ "id": "worker", "status": { "type": "unpaired" } }),
                json!({ "id": "pro", "status": { "type": "incompatible", "reason": { "type": "protocol-mismatch", "worker": 2, "server": 3 } } }),
            ]),
            [
                "gpu     online        linux/x64",
                "laptop  offline",
                "worker  unpaired",
                "pro     incompatible  o worker fala o protocolo 2, este servidor precisa de 3; atualize o opencode-worker naquela máquina",
            ]
            .join(EOL)
        );
        // A worker newer than the server, and one whose first message the server could not read.
        assert_eq!(
            format_machine_list(&[json!({ "id": "a", "status": { "type": "incompatible", "reason": { "type": "protocol-mismatch", "worker": 4, "server": 3 } } })]),
            "a  incompatible  o worker fala o protocolo 4, este servidor precisa de 3; atualize o OpenCode neste servidor"
        );
        assert_eq!(
            format_machine_list(&[json!({ "id": "a", "status": { "type": "incompatible", "reason": { "type": "protocol-error" } } })]),
            "a  incompatible  o worker enviou uma primeira mensagem que este servidor não consegue ler; atualize o opencode-worker naquela máquina"
        );
    }

    fn body_error(body: Value, name: Option<&str>) -> String {
        let message = body["message"].as_str().unwrap_or_default().to_string();
        format_error_body(Some(&body), &message, name)
    }

    #[test]
    fn errors_are_actionable() {
        let forbidden = body_error(json!({ "_tag": "ForbiddenError", "message": "disabled" }), None);
        assert!(forbidden.contains("OPENCODE_FLAGS=machines"));
        assert!(forbidden.contains("experimental.machines: true"));
        assert_eq!(
            forbidden,
            "Máquinas são experimentais e estão desativadas neste servidor. Ative com OPENCODE_FLAGS=machines ou experimental.machines: true na sua configuração."
        );
        let invalid = body_error(json!({ "_tag": "InvalidRequestError", "kind": "invalid_name", "message": "bad" }), Some("Bad"));
        assert_eq!(
            invalid,
            "\"Bad\" não é um nome de máquina válido. Use letras minúsculas, dígitos e hífens, começando com uma letra, de 2 a 63 caracteres, e não \"local\"."
        );
        assert!(body_error(json!({ "_tag": "InvalidRequestError", "kind": "invalid_name", "message": "bad" }), None).starts_with("Esse nome não é"));
        // Any other invalid request is the server's message.
        assert_eq!(body_error(json!({ "_tag": "InvalidRequestError", "kind": "Payload", "message": "Missing key" }), Some("x")), "Missing key");
        let conflict = body_error(json!({ "_tag": "ConflictError", "resource": "gpu", "message": "paired" }), Some("gpu"));
        assert!(conflict.contains("--replace"));
        assert!(conflict.contains("não conseguirá mais conectar"));
        assert!(conflict.starts_with("Máquina \"gpu\" já está pareada."));
        assert!(body_error(json!({ "_tag": "ConflictError", "message": "paired" }), None).starts_with("Esta máquina já está pareada."));
        assert_eq!(body_error(json!({ "_tag": "MachineNotFoundError", "machine": "x", "message": "missing" }), Some("x")), "Nenhuma máquina chamada \"x\".");
        assert_eq!(body_error(json!({ "_tag": "MachineNotFoundError", "machine": "y", "message": "missing" }), None), "Nenhuma máquina chamada \"y\".");
        assert_eq!(format_machine_error(&Failure::Other("Could not reach server".into()), Some("x")), "Could not reach server");
    }

    /// `machine.test.ts` (2.4.5) "prints an online machine's worker version".
    #[test]
    fn list_prints_an_online_machines_worker_version() {
        assert_eq!(
            format_machine_list(&[
                json!({ "id": "gpu", "status": { "type": "online", "os": "linux", "arch": "x64", "version": "0.2.0", "connection": { "type": "websocket" } } }),
                json!({ "id": "mac", "status": { "type": "online", "os": "darwin", "arch": "arm64", "version": "0.3.0" } }),
                json!({ "id": "old", "status": { "type": "online", "os": "linux", "arch": "x64" } }),
            ]),
            ["gpu  online  linux/x64  v0.2.0  websocket", "mac  online  darwin/arm64  v0.3.0", "old  online  linux/x64"].join(EOL)
        );
    }

    /// "describes update %j".
    #[test]
    fn describes_updates() {
        let cases = [
            (json!({ "state": "up-to-date" }), "gpu já roda o worker 0.3.0."),
            (json!({ "state": "downloading" }), "gpu está baixando o worker 0.3.0."),
            (json!({ "state": "restarting" }), "gpu está reiniciando no worker 0.3.0."),
            (
                json!({ "state": "draining", "runningProcesses": 1, "activeForwards": 2 }),
                "gpu tem o worker 0.3.0 pronto e reinicia quando 1 comando em execução e 2 encaminhamentos de porta terminarem.",
            ),
            (json!({ "state": "draining" }), "gpu tem o worker 0.3.0 pronto e reinicia quando 0 comandos em execução e 0 encaminhamentos de porta terminarem."),
        ];
        for (mut result, line) in cases {
            result["machine"] = json!("gpu");
            result["version"] = json!("0.3.0");
            assert_eq!(format_machine_update(&result), line);
        }
    }

    fn client_error(body: Value) -> Failure {
        Failure::Client(ClientError::Declared { status: 400, body })
    }

    /// "formats update errors with the server's own words".
    #[test]
    fn formats_update_errors_with_the_servers_own_words() {
        let words = |body: Value, name: Option<&str>| format_machine_update_error(&client_error(body), name);
        assert_eq!(
            words(json!({ "_tag": "ConflictError", "resource": "gpu", "message": "gpu's worker did not update: busy" }), None),
            "gpu's worker did not update: busy"
        );
        assert_eq!(words(json!({ "_tag": "ServiceUnavailableError", "service": "gpu", "message": "gpu is offline" }), None), "gpu is offline");
        assert_eq!(words(json!({ "_tag": "InvalidRequestError", "kind": "invalid_version", "message": "not a version" }), None), "not a version");
        assert_eq!(words(json!({ "_tag": "MachineNotFoundError", "machine": "x", "message": "missing" }), Some("x")), "Nenhuma máquina chamada \"x\".");
        assert!(words(json!({ "_tag": "ForbiddenError", "message": "disabled" }), None).contains("OPENCODE_FLAGS=machines"));
    }

    type UpdateAnswer = Box<dyn Fn(&Value) -> Result<Value, Value> + Send + Sync>;

    struct Fake {
        lists: Vec<Value>,
        update: Option<UpdateAnswer>,
    }

    struct Outcome {
        updates: Vec<Value>,
        lists: usize,
        stdout: Vec<String>,
        stderr: Vec<String>,
        failed: Result<bool, String>,
    }

    /// `update(options, fake)`: runs `machine update` against a server whose machine list answers each of `lists` in
    /// turn, repeating the last, and whose update answers with `update`. Polls without sleeping, three times at most.
    async fn update(options: UpdateOptions, fake: Fake) -> Outcome {
        use axum::extract::{Path, State};
        use std::sync::{Arc, Mutex};
        #[derive(Default)]
        struct Seen {
            updates: Vec<Value>,
            lists: usize,
        }
        let seen: Arc<Mutex<Seen>> = Arc::default();
        let fake = Arc::new(fake);
        let state = (seen.clone(), fake.clone());
        type St = (Arc<Mutex<Seen>>, Arc<Fake>);
        let app = axum::Router::new()
            .route(
                "/api/experimental/machine",
                axum::routing::get(|State((seen, fake)): State<St>| async move {
                    let mut seen = seen.lock().unwrap();
                    let list = fake.lists.get(seen.lists.min(fake.lists.len().saturating_sub(1))).cloned().unwrap_or(json!([]));
                    seen.lists += 1;
                    axum::Json(json!({ "data": list }))
                }),
            )
            .route(
                "/api/experimental/machine/{name}/update",
                axum::routing::post(|State((seen, fake)): State<St>, Path(name): Path<String>, axum::Json(body): axum::Json<Value>| async move {
                    use axum::response::IntoResponse;
                    let mut request = body.clone();
                    request["name"] = json!(name);
                    seen.lock().unwrap().updates.push(request.clone());
                    match fake.update.as_ref().map(|f| f(&request)) {
                        Some(Ok(mut answer)) => {
                            answer["machine"] = json!(name);
                            axum::Json(json!({ "data": answer })).into_response()
                        }
                        Some(Err(error)) => (axum::http::StatusCode::CONFLICT, axum::Json(error)).into_response(),
                        None => (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "unexpected update").into_response(),
                    }
                }),
            )
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Client::new(&crate::client::Endpoint { url, password: None });
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let failed = run_machine_update(
            &client,
            &options,
            &mut |line| stdout.push(line),
            &mut |line| stderr.push(line),
            std::time::Duration::ZERO,
            3,
        )
        .await
        .map_err(|e| format_machine_error(&e, options.name.as_deref()));
        server.abort();
        let seen = seen.lock().unwrap();
        Outcome { updates: seen.updates.clone(), lists: seen.lists, stdout, stderr, failed }
    }

    fn named(name: &str) -> UpdateOptions {
        UpdateOptions { name: Some(name.into()), ..Default::default() }
    }

    fn answer(value: Value) -> Option<UpdateAnswer> {
        Some(Box::new(move |_| Ok(value.clone())))
    }

    fn online(id: &str, version: &str) -> Value {
        json!({ "id": id, "status": { "type": "online", "os": "linux", "arch": "x64", "version": version } })
    }

    #[tokio::test]
    async fn updates_one_machine_draining_by_default() {
        let r = update(named("gpu"), Fake { lists: vec![], update: answer(json!({ "version": "0.2.0", "state": "downloading" })) }).await;
        assert_eq!(r.updates, [json!({ "name": "gpu", "mode": "drain" })]);
        assert_eq!(r.stdout, ["gpu está baixando o worker 0.2.0."]);
        assert!(r.stderr.is_empty());
        assert_eq!(r.failed, Ok(false));
    }

    #[tokio::test]
    async fn passes_to_as_the_version_and_force_as_the_mode() {
        let options = UpdateOptions { to: Some("0.3.0".into()), force: true, ..named("gpu") };
        let r = update(options, Fake { lists: vec![], update: answer(json!({ "version": "0.3.0", "state": "restarting" })) }).await;
        assert_eq!(r.updates, [json!({ "name": "gpu", "version": "0.3.0", "mode": "force" })]);
        assert_eq!(r.stdout, ["gpu está reiniciando no worker 0.3.0."]);
    }

    #[tokio::test]
    async fn reports_a_refusal_and_fails() {
        let refuse: UpdateAnswer = Box::new(|_| {
            Err(json!({ "_tag": "ConflictError", "resource": "gpu", "message": "gpu's worker did not update: no update source" }))
        });
        let r = update(UpdateOptions { to: Some("0.3.0".into()), ..named("gpu") }, Fake { lists: vec![], update: Some(refuse) }).await;
        assert!(r.stdout.is_empty());
        assert_eq!(r.stderr, ["gpu's worker did not update: no update source"]);
        assert_eq!(r.failed, Ok(true));
    }

    #[tokio::test]
    async fn needs_exactly_one_of_a_name_and_all() {
        let none = update(UpdateOptions::default(), Fake { lists: vec![], update: None }).await;
        assert_eq!(none.failed, Err("Informe um nome de máquina, ou --all para atualizar todas as máquinas online.".into()));
        let both = update(UpdateOptions { all: true, ..named("gpu") }, Fake { lists: vec![], update: None }).await;
        assert_eq!(both.failed, Err("Informe um nome de máquina ou --all, não ambos.".into()));
    }

    #[tokio::test]
    async fn all_updates_every_online_machine_notes_the_rest_and_fails_when_any_update_fails() {
        let list = json!([
            online("gpu", "0.1.0"),
            online("cpu", "0.1.0"),
            { "id": "laptop", "status": { "type": "offline" } },
            { "id": "fresh", "status": { "type": "unpaired" } },
            { "id": "pro", "status": { "type": "incompatible", "reason": { "type": "protocol-mismatch", "worker": 2, "server": 3 } } },
        ]);
        let answer: UpdateAnswer = Box::new(|request| {
            if request["name"] == "cpu" {
                return Err(json!({ "_tag": "ServiceUnavailableError", "service": "cpu", "message": "cpu did not answer" }));
            }
            Ok(json!({ "version": "0.2.0", "state": "draining", "runningProcesses": 2, "activeForwards": 0 }))
        });
        let r = update(UpdateOptions { all: true, ..Default::default() }, Fake { lists: vec![list], update: Some(answer) }).await;
        let mut names: Vec<String> = r.updates.iter().map(|u| u["name"].as_str().unwrap().to_string()).collect();
        names.sort();
        assert_eq!(names, ["cpu", "gpu"]);
        assert_eq!(
            r.stdout,
            [
                "Pulando laptop: offline.",
                "Pulando fresh: unpaired.",
                "Pulando pro: incompatível, o worker fala o protocolo 2, este servidor precisa de 3; atualize o opencode-worker naquela máquina.",
                "gpu tem o worker 0.2.0 pronto e reinicia quando 2 comandos em execução e 0 encaminhamentos de porta terminarem.",
            ]
        );
        assert_eq!(r.stderr, ["cpu did not answer"]);
        assert_eq!(r.failed, Ok(true));
    }

    #[tokio::test]
    async fn all_with_no_online_machine_updates_nothing() {
        let lists = vec![json!([{ "id": "laptop", "status": { "type": "offline" } }])];
        let r = update(UpdateOptions { all: true, ..Default::default() }, Fake { lists, update: None }).await;
        assert!(r.updates.is_empty());
        assert_eq!(r.stdout, ["Pulando laptop: offline.", "Nenhuma máquina online para atualizar."]);
        assert_eq!(r.failed, Ok(false));
    }

    #[tokio::test]
    async fn wait_polls_until_the_machine_is_back_on_the_new_version() {
        let lists = vec![json!([online("gpu", "0.2.0")]), json!([{ "id": "gpu", "status": { "type": "offline" } }]), json!([online("gpu", "0.3.0")])];
        let options = UpdateOptions { to: Some("0.3.0".into()), wait: true, ..named("gpu") };
        let r = update(options, Fake { lists, update: answer(json!({ "version": "0.3.0", "state": "downloading" })) }).await;
        assert_eq!(r.lists, 3);
        assert_eq!(r.stdout, ["gpu está baixando o worker 0.3.0.", "gpu está online no worker 0.3.0."]);
        assert_eq!(r.failed, Ok(false));
    }

    #[tokio::test]
    async fn wait_does_not_poll_for_a_machine_already_up_to_date() {
        let options = UpdateOptions { wait: true, ..named("gpu") };
        let r = update(options, Fake { lists: vec![], update: answer(json!({ "version": "0.2.0", "state": "up-to-date" })) }).await;
        assert_eq!(r.lists, 0);
        assert_eq!(r.stdout, ["gpu já roda o worker 0.2.0."]);
        assert_eq!(r.failed, Ok(false));
    }

    #[tokio::test]
    async fn wait_times_out_and_fails_when_the_machine_does_not_come_back_on_the_version() {
        let options = UpdateOptions { to: Some("0.3.0".into()), wait: true, ..named("gpu") };
        let lists = vec![json!([online("gpu", "0.2.0")])];
        let r = update(options, Fake { lists, update: answer(json!({ "version": "0.3.0", "state": "downloading" })) }).await;
        assert_eq!(r.lists, 3);
        assert_eq!(r.stderr, ["Tempo esgotado após 0s aguardando gpu voltar no worker 0.3.0; está rodando 0.2.0."]);
        assert_eq!(r.failed, Ok(true));
    }

    #[tokio::test]
    async fn wait_fails_when_the_machine_comes_back_incompatible() {
        let options = UpdateOptions { wait: true, ..named("gpu") };
        let lists = vec![json!([{ "id": "gpu", "status": { "type": "incompatible", "reason": { "type": "protocol-error" } } }])];
        let r = update(options, Fake { lists, update: answer(json!({ "version": "0.3.0", "state": "restarting" })) }).await;
        assert_eq!(r.lists, 1);
        assert_eq!(
            r.stderr,
            ["gpu voltou incompatível: o worker enviou uma primeira mensagem que este servidor não consegue ler; atualize o opencode-worker naquela máquina."]
        );
        assert_eq!(r.failed, Ok(true));
    }

}
