//! The command tree (`cli/src/commands/commands.ts`), declared as data so the Effect-CLI
//! compatible parser (`parse.rs`) and help renderer (`help.rs`) can walk it.

/// Value primitive of a flag or argument (`effect/cli` `Primitive`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Prim {
    Bool,
    Str,
    /// `Flag.Int`, optionally checked (`Schema.Int.check(...)`).
    Int(IntCheck),
    Choice(&'static [&'static str]),
    /// `Flag.KeyValuePair` — collected into one record.
    KeyValue,
    /// `Flag.String` + `Schema.NonEmptyString`.
    NonEmpty,
    /// `serverURLFlag`: `pair --url` and `machine add --url` (`Flag.mapTryCatch(parseServerURL)`).
    ServerUrl,
    /// The global `--server` flag (`Flag.mapTryCatch(inferServerURL)`): a bare host gets a scheme inferred.
    InferServerUrl,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IntCheck {
    None,
    Min(i64),
    Between(i64, i64),
}

/// How many values a flag yields (`Flag.withDefault`, `Flag.optional`, `Flag.atMost`, ...).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Arity {
    /// Boolean with default false / string with default.
    Default(&'static str),
    Optional,
    /// `Flag.atMost(n)` (`max`) / `Flag.atLeast(0)`: every occurrence.
    Many { max: Option<usize> },
}

#[derive(Debug, Clone)]
pub struct FlagDef {
    /// Input key (TS property name).
    pub key: &'static str,
    pub name: &'static str,
    pub alias: Option<&'static str>,
    pub description: Option<&'static str>,
    pub prim: Prim,
    pub arity: Arity,
    pub hidden: bool,
    /// Help metavar overriding the type name (`Flag.withMetavar`).
    pub metavar: Option<&'static str>,
    /// The raw value of a bare flag (`Flag.withOptionalValue`): the flag never takes the next argument, only an
    /// attached `=value`, and help shows its type as `[=metavar]`.
    pub optional_value: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ArgMode {
    Required,
    Optional,
    Variadic { min: usize, max: Option<usize> },
}

#[derive(Debug, Clone)]
pub struct ArgDef {
    pub key: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub prim: Prim,
    pub mode: ArgMode,
}

#[derive(Debug, Clone)]
pub enum Param {
    Flag(FlagDef),
    Arg(ArgDef),
}

#[derive(Debug, Clone)]
pub struct Cmd {
    pub name: &'static str,
    pub alias: Option<&'static str>,
    pub description: &'static str,
    pub params: Vec<Param>,
    pub subcommands: Vec<Cmd>,
    /// Whether a handler is registered (`$` for groups).
    pub handler: bool,
    /// `Command.withGlobalFlags`: settings accepted anywhere on this command and its descendants.
    pub globals: Vec<FlagDef>,
    /// `Command.unlisted` (`hidden` in `Spec.make`): still parses, but stays out of its parent's help,
    /// completions, typo suggestions and wizard.
    pub hidden: bool,
}

impl Cmd {
    pub fn flags(&self) -> impl Iterator<Item = &FlagDef> {
        self.params.iter().filter_map(|p| match p {
            Param::Flag(f) => Some(f),
            _ => None,
        })
    }
    pub fn args(&self) -> impl Iterator<Item = &ArgDef> {
        self.params.iter().filter_map(|p| match p {
            Param::Arg(a) => Some(a),
            _ => None,
        })
    }
    pub fn find(&self, name: &str) -> Option<&Cmd> {
        self.subcommands.iter().find(|c| c.name == name || c.alias == Some(name))
    }
    /// The subcommands help, completions, typo suggestions and the wizard show.
    pub fn listed(&self) -> impl Iterator<Item = &Cmd> {
        self.subcommands.iter().filter(|c| !c.hidden)
    }
    fn globals(mut self, g: Vec<FlagDef>) -> Cmd {
        self.globals = g;
        self
    }
    fn hidden(mut self) -> Cmd {
        self.hidden = true;
        self
    }
}

// ---------------------------------------------------------------------------------------------
// builders

fn flag(key: &'static str, name: &'static str, prim: Prim, arity: Arity) -> FlagDef {
    FlagDef { key, name, alias: None, description: None, prim, arity, hidden: false, metavar: None, optional_value: None }
}

impl FlagDef {
    fn alias(mut self, a: &'static str) -> Self {
        self.alias = Some(a);
        self
    }
    fn desc(mut self, d: &'static str) -> Self {
        self.description = Some(d);
        self
    }
    fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }
    pub fn metavar(mut self, m: &'static str) -> Self {
        self.metavar = Some(m);
        self
    }
    fn p(self) -> Param {
        Param::Flag(self)
    }
}

/// `CliFlag.optionalValue(name, metavar)` (`cli/src/framework/flag.ts`): `--name` and `--name=` give `true`,
/// `--name=value` the value; like git's `--color[=when]`, the next argument is never consumed.
fn optional_value(key: &'static str, name: &'static str, metavar: &'static str) -> FlagDef {
    let mut f = flag(key, name, Prim::Str, Arity::Optional).metavar(metavar);
    f.optional_value = Some("");
    f
}

fn boolean(key: &'static str, name: &'static str) -> FlagDef {
    flag(key, name, Prim::Bool, Arity::Default("false"))
}
fn string(key: &'static str, name: &'static str) -> FlagDef {
    flag(key, name, Prim::Str, Arity::Optional)
}
fn arg(key: &'static str, name: &'static str, description: &'static str, mode: ArgMode) -> Param {
    Param::Arg(ArgDef { key, name, description, prim: Prim::Str, mode })
}

fn cmd(name: &'static str, description: &'static str, params: Vec<Param>) -> Cmd {
    Cmd { name, alias: None, description, params, subcommands: vec![], handler: true, globals: vec![], hidden: false }
}
fn group(name: &'static str, description: &'static str, subcommands: Vec<Cmd>) -> Cmd {
    Cmd { name, alias: None, description, params: vec![], subcommands, handler: false, globals: vec![], hidden: false }
}

/// `Standalone` (`GlobalFlag.Setting("standalone")`).
pub fn standalone_flag() -> FlagDef {
    boolean("standalone", "standalone").desc("Rodar com um servidor privado em vez do serviço em segundo plano")
}

/// `Server` (`GlobalFlag.Setting("server")`).
pub fn server_flag() -> FlagDef {
    flag("server", "server", Prim::InferServerUrl, Arity::Optional)
        .desc("Conectar a uma URL de servidor em vez do serviço em segundo plano")
}

/// `ServerFlags`: the server settings, accepted anywhere in the commands that declare them (2.2).
fn server_flags() -> Vec<FlagDef> {
    vec![standalone_flag(), server_flag()]
}

/// `ServerParams`: the root (default TUI) keeps them as its own flags.
fn server_params() -> Vec<Param> {
    server_flags().into_iter().map(FlagDef::p).collect()
}

/// `serverURLFlag(description)`: `--url`, an HTTP(S) server URL without credentials, query or fragment.
fn server_url_flag(description: &'static str) -> Param {
    flag("url", "url", Prim::ServerUrl, Arity::Optional).desc(description).p()
}

fn permission_params() -> Vec<Param> {
    vec![
        boolean("auto", "auto").desc("Aprovar automaticamente permissões não negadas explicitamente").p(),
        boolean("yolo", "yolo").hidden().p(),
        boolean("dangerouslySkipPermissions", "dangerously-skip-permissions").hidden().p(),
    ]
}

/// `LoginParams`: `auth login` and the hidden top-level `login` shortcut.
fn login_params() -> Vec<Param> {
    vec![
        arg("target", "target", "ID, nome da integração ou URL de provedor well-known", ArgMode::Optional),
        string("method", "method").desc("ID do método de autenticação").p(),
        flag("answer", "answer", Prim::Str, Arity::Many { max: Some(100) })
            .desc("Resposta do formulário do provedor (chave=valor; repetir para vários campos)")
            .p(),
    ]
}

fn with(mut a: Vec<Param>, b: Vec<Param>) -> Vec<Param> {
    a.extend(b);
    a
}

/// The product name as shown to users, with spaces: prose, descriptions and `--version` name the product;
/// command position (usage lines, the wizard's built command line, spawnable hints) uses [`CLI_NAME`].
pub const DISPLAY_NAME: &str = "OpenCode PocoServer Rs";
/// The command token (`OPENCODE_CLI_NAME` build constant upstream): the name the shipped binary carries
/// (`PocoServer`), kept a single token so usage lines and completions stay runnable as printed.
pub const CLI_NAME: &str = "PocoServer";

/// OpenCode PocoServer Rs's own `upgrade` texts (upstream upgrades through an install method; it installs its GitHub releases).
pub const UPGRADE_DESCRIPTION: &str = "Atualizar o OpenCode PocoServer Rs para a última release do GitHub, ou para a versão indicada";
pub const METHOD_DESCRIPTION: &str = "Ignorado: o OpenCode PocoServer Rs instala apenas das suas releases do GitHub";
pub const YES_DESCRIPTION: &str = "Substituir um build local sem perguntar (obrigatório sem terminal interativo)";

pub const UPDATER_METHODS: &[&str] = &["curl", "npm", "pnpm", "bun", "yarn", "vp", "brew", "winget"];
pub const PATH_NAMES: &[&str] = &["db", "home", "data", "config", "cache", "state", "tmp", "bin", "log", "repos"];

/// Global flags (`GlobalFlag.BuiltIns` + the app's `--print-logs`), in help order.
pub fn global_flags() -> Vec<FlagDef> {
    vec![
        boolean("help", "help").alias("h").desc("Mostrar informações de ajuda"),
        boolean("version", "version").alias("v").desc("Mostrar informações de versão"),
        boolean("wizard", "wizard").desc("Iniciar o modo wizard para um comando"),
        flag("completions", "completions", Prim::Choice(&["bash", "zsh", "fish", "powershell", "sh", "pwsh"]), Arity::Optional)
            .metavar("<bash|zsh|fish|powershell|sh|pwsh>")
            .desc("Imprimir script de completions do shell"),
        flag(
            "logLevel",
            "log-level",
            Prim::Choice(&["all", "trace", "debug", "info", "warn", "warning", "error", "fatal", "none"]),
            Arity::Optional,
        )
        .desc("Define o nível mínimo de log")
        .metavar("<all|trace|debug|info|warn|warning|error|fatal|none>"),
        boolean("printLogs", "print-logs").desc("Imprimir logs em stderr (logs do servidor exigem --standalone)"),
    ]
}

/// The full command tree.
pub fn root() -> Cmd {
    let continue_flag = || boolean("continue", "continue").alias("c").desc("Continuar a última sessão").p();
    let session_flag =
        || string("session", "session").alias("s").desc("ID da sessão para continuar, ou criar se não existir").p();
    let mut root = cmd(
        CLI_NAME,
        "Interface de linha de comando do OpenCode PocoServer Rs",
        with(
            with(server_params(), permission_params()),
            vec![
                arg("directory", "directory", "Diretório onde iniciar o OpenCode", ArgMode::Optional),
                continue_flag(),
                session_flag(),
                string("prompt", "prompt").alias("p").desc("Prompt a usar").p(),
            ],
        ),
    );
    let mut upgrade = cmd(
        "upgrade",
        UPGRADE_DESCRIPTION,
        vec![
            arg("target", "target", "Versão para atualizar (com ou sem o v inicial)", ArgMode::Optional),
            flag("method", "method", Prim::Choice(UPDATER_METHODS), Arity::Optional)
                .alias("m")
                .desc(METHOD_DESCRIPTION)
                .p(),
            boolean("yes", "yes").alias("y").desc(YES_DESCRIPTION).p(),
        ],
    );
    upgrade.alias = Some("update");
    let paths_arg = Param::Arg(ArgDef {
        key: "name",
        name: "name",
        description: "Imprimir apenas um caminho: db, home, data, config, cache, state, tmp, bin, log, repos",
        prim: Prim::Choice(PATH_NAMES),
        mode: ArgMode::Optional,
    });
    let format = |choices: &'static [&'static str], default: &'static str| {
        flag("format", "format", Prim::Choice(choices), Arity::Default(default)).desc("Formato de saída").p()
    };
    root.subcommands = vec![
        upgrade,
        cmd(
            "uninstall",
            "Desinstalar o OpenCode, mantendo dados de sessão, configuração e estado",
            vec![
                boolean("dryRun", "dry-run").desc("Mostrar o que seria removido sem remover").p(),
                boolean("force", "force").alias("f").desc("Pular prompts de confirmação").p(),
            ],
        ),
        cmd("acp", "Iniciar um servidor Agent Client Protocol", vec![
            boolean("login", "login").desc("Executar o login em vez de iniciar o servidor").p(),
        ]),
        cmd(
            "api",
            "Fazer uma requisição ao servidor em execução",
            vec![
                arg(
                    "request",
                    "operation | method path",
                    "ID da operação OpenAPI, ou um método HTTP seguido de um caminho",
                    ArgMode::Variadic { min: 1, max: Some(2) },
                ),
                string("data", "data").alias("d").desc("Corpo da requisição").p(),
                flag("header", "header", Prim::Str, Arity::Many { max: Some(100) }).alias("H").desc("Header da requisição no formato nome:valor").p(),
                flag("param", "param", Prim::KeyValue, Arity::Optional).desc("Parâmetro de caminho ou consulta da OpenAPI").p(),
            ],
        )
        .globals(server_flags()),
        group(
            "debug",
            "Ferramentas de depuração e solução de problemas",
            vec![
                cmd("agents", "Listar todos os agentes", vec![]).globals(server_flags()),
                cmd("config", "Listar fontes de configuração", vec![]).globals(server_flags()),
                cmd(
                    "heap-dump",
                    "Escrever um snapshot de heap do servidor em execução e imprimir seu caminho",
                    vec![
                        string("directory", "directory")
                            .desc("Diretório onde escrever o snapshot em vez do diretório de log do servidor")
                            .p(),
                    ],
                )
                .globals(vec![server_flag()]),
                cmd("paths", "Mostrar caminhos globais (dados, configuração, cache, estado)", vec![paths_arg]),
            ],
        ),
        group(
            "auth",
            "gerenciar integrações e credenciais",
            vec![
                cmd("list", "listar integrações e credenciais", vec![format(&["default", "json"], "default")]),
                cmd("login", "conectar uma integração", login_params()),
                cmd(
                    "logout",
                    "sair de uma conta salva",
                    with(
                        vec![],
                        vec![
                            arg("target", "target", "ID ou nome da integração", ArgMode::Optional),
                            arg(
                                "credential",
                                "credential",
                                "ID ou rótulo da credencial (abre um seletor de contas quando omitido)",
                                ArgMode::Optional,
                            ),
                        ],
                    ),
                ),
                cmd(
                    "export",
                    "imprimir credenciais salvas, incluindo segredos, como JSON",
                    with(
                        vec![],
                        vec![arg(
                            "target",
                            "target",
                            "ID ou nome da integração (exporta todas quando omitido)",
                            ArgMode::Optional,
                        )],
                    ),
                ),
                cmd(
                    "import",
                    "importar credenciais exportadas pelo auth export",
                    with(
                        vec![],
                        vec![arg("file", "file", "Arquivo JSON para importar (lê de stdin quando omitido)", ArgMode::Optional)],
                    ),
                ),
                cmd(
                    "switch",
                    "trocar a conta ativa de uma integração",
                    with(
                        vec![],
                        vec![
                            arg("target", "target", "ID ou nome da integração", ArgMode::Optional),
                            arg(
                                "credential",
                                "credential",
                                "ID ou rótulo da credencial (abre um seletor de contas quando omitido)",
                                ArgMode::Optional,
                            ),
                        ],
                    ),
                ),
            ],
        )
        .globals(server_flags()),
        cmd("login", "Conectar uma integração (alias de auth login)", login_params()).hidden().globals(server_flags()),
        group(
            "mcp",
            "Gerenciar servidores MCP (Model Context Protocol)",
            vec![
                cmd("list", "Listar servidores MCP configurados e seu status", vec![]).globals(server_flags()),
                cmd(
                    "add",
                    "Adicionar um servidor MCP à sua configuração",
                    vec![
                        arg("name", "name", "Nome do servidor MCP", ArgMode::Required),
                        arg(
                            "command",
                            "command",
                            "Comando e argumentos de um servidor local, passados após --",
                            ArgMode::Variadic { min: 0, max: None },
                        ),
                        string("url", "url").desc("URL de um servidor MCP remoto").p(),
                        flag("header", "header", Prim::KeyValue, Arity::Optional)
                            .desc("Header HTTP de um servidor remoto, como nome=valor")
                            .p(),
                        flag("env", "env", Prim::KeyValue, Arity::Optional)
                            .desc("Variável de ambiente de um servidor local, como nome=valor")
                            .p(),
                        boolean("global", "global").desc("Escrever na configuração global em vez da do projeto").p(),
                    ],
                ),
                cmd("auth", "Autenticar em um servidor MCP remoto com OAuth", vec![arg(
                    "name",
                    "name",
                    "Nome do servidor MCP",
                    ArgMode::Optional,
                )]).globals(server_flags()),
                cmd("logout", "Remover credenciais OAuth salvas de um servidor MCP", vec![arg(
                    "name",
                    "name",
                    "Nome do servidor MCP",
                    ArgMode::Required,
                )]).globals(server_flags()),
            ],
        ),
        group(
            "plugin",
            "Gerenciar plugins",
            vec![
                cmd("list", "Listar plugins", vec![boolean("builtin", "builtin").desc("Incluir plugins internos do servidor").p()])
                    .globals(server_flags()),
                cmd("add", "Instalar um plugin e adicioná-lo à configuração global", vec![arg(
                    "package",
                    "package",
                    "Especificador de pacote npm ou Git",
                    ArgMode::Required,
                )]),
                cmd("check", "Verificar atualizações dos plugins de pacote", vec![arg(
                    "target",
                    "target",
                    "Alvo de pacote configurado",
                    ArgMode::Optional,
                )]).globals(server_flags()),
                cmd("update", "Atualizar plugins de pacote", vec![arg(
                    "target",
                    "target",
                    "Alvo de pacote configurado; omita para atualizar todos os desatualizados",
                    ArgMode::Optional,
                )]).globals(server_flags()),
                cmd("remove", "Remover um plugin da configuração global", vec![arg(
                    "package",
                    "package",
                    "especificador do pacote configurado",
                    ArgMode::Required,
                )]),
            ],
        ),
        cmd("models", "Listar todos os modelos disponíveis", vec![]).globals(server_flags()),
        cmd(
            "stats",
            "Mostrar estatísticas de uso compartilháveis",
            with(
                vec![],
                vec![
                    flag("days", "days", Prim::Int(IntCheck::Min(0)), Arity::Optional).desc("Mostrar os últimos N dias; 0 significa hoje").p(),
                    flag("year", "year", Prim::Int(IntCheck::Between(1970, 9999)), Arity::Optional).desc("Mostrar um ano civil").p(),
                    boolean("all", "all").desc("Mostrar estatísticas de toda a vida").p(),
                    string("project", "project").desc("Filtrar por ID de projeto, ou usar \".\" para o projeto atual").p(),
                    boolean("models", "models").desc("Mostrar uso de modelos").p(),
                    boolean("tools", "tools").desc("Mostrar confiabilidade das ferramentas").p(),
                    boolean("cost", "cost").desc("Mostrar detalhes de custo e tokens").p(),
                    boolean("full", "full").desc("Mostrar todas as seções detalhadas").p(),
                    flag("limit", "limit", Prim::Int(IntCheck::Min(1)), Arity::Default("5"))
                        .desc("Número de linhas nas seções detalhadas")
                        .p(),
                    boolean("json", "json").desc("Imprimir estatísticas como JSON").p(),
                ],
            ),
        )
        .globals(server_flags()),
        cmd(
            "mini",
            "Iniciar a interface interativa mínima",
            with(
                vec![],
                vec![
                    continue_flag(),
                    session_flag(),
                    boolean("fork", "fork").desc("Bifurcar a sessão ao continuar").p(),
                    flag("replay", "replay", Prim::Bool, Arity::Optional)
                        .desc("Restaurar o histórico da sessão na retomada e no redimensionamento (desative com --no-replay)")
                        .p(),
                    flag("replayLimit", "replay-limit", Prim::Int(IntCheck::None), Arity::Optional)
                        .desc("Limitar o replay às N mensagens mais recentes (padrão: 200)")
                        .p(),
                    string("model", "model").alias("m").desc("Modelo a usar, no formato provedor/modelo").p(),
                    string("agent", "agent").desc("Agente a usar").p(),
                    string("prompt", "prompt").alias("p").desc("Prompt a usar").p(),
                    boolean("demo", "demo").hidden().p(),
                ],
            ),
        )
        .globals(server_flags()),
        cmd(
            "run",
            "Executar o OpenCode com uma mensagem",
            with(
                with(
                    vec![],
                    vec![
                        arg("message", "message", "Mensagem a enviar", ArgMode::Variadic { min: 0, max: None }),
                        continue_flag(),
                        session_flag(),
                        boolean("fork", "fork").desc("Bifurcar a sessão antes de continuar").p(),
                        optional_value("worktree", "worktree", "name")
                            .alias("w")
                            .desc("Iniciar uma nova sessão em um novo worktree git, opcionalmente com este nome")
                            .p(),
                        string("model", "model").alias("m").desc("Modelo a usar, no formato provedor/modelo#variante").p(),
                        string("agent", "agent").desc("Agente a usar").p(),
                        format(&["default", "json"], "default"),
                        flag("file", "file", Prim::Str, Arity::Many { max: Some(100) }).alias("f").desc("Arquivo para anexar à mensagem").p(),
                        string("title", "title").desc("Título da sessão").p(),
                        boolean("archived", "archived")
                            .desc("Criar a sessão arquivada para que ela não apareça nas listas (útil para scripts ou CI)")
                            .p(),
                        boolean("thinking", "thinking").desc("Mostrar blocos de pensamento").p(),
                    ],
                ),
                permission_params(),
            ),
        )
        .globals(server_flags()),
        group(
            "session",
            "Gerenciar sessões",
            vec![
                cmd(
                    "list",
                    "Listar sessões de nível superior do projeto atual, mais recentes primeiro",
                    with(
                        vec![],
                        vec![
                            flag("maxCount", "max-count", Prim::Int(IntCheck::Min(1)), Arity::Optional)
                                .alias("n")
                                .desc("Limitar às N sessões mais recentes (padrão: 100)")
                                .p(),
                            format(&["table", "json"], "table"),
                        ],
                    ),
                ),
                cmd(
                    "delete",
                    "Apagar uma sessão e suas sessões filhas",
                    with(vec![], vec![arg("sessionID", "sessionID", "ID da sessão a apagar", ArgMode::Required)]),
                ),
                cmd(
                    "export",
                    "Exportar dados da sessão como JSON",
                    with(
                        vec![],
                        vec![
                            arg("session", "session", "ID da sessão a exportar", ArgMode::Optional),
                            boolean("sanitize", "sanitize").desc("Ocultar dados sensíveis da transcrição e dos arquivos").p(),
                        ],
                    ),
                ),
                cmd(
                    "import",
                    "Importar dados de sessão de um arquivo JSON ou URL",
                    with(
                        vec![],
                        vec![
                            arg("file", "file", "Arquivo JSON ou URL a importar", ArgMode::Required),
                            string("directory", "directory").desc("Diretório onde importar a sessão").p(),
                        ],
                    ),
                ),
            ],
        )
        .globals(server_flags()),
        group(
            "service",
            "Gerenciar o servidor em segundo plano",
            vec![
                cmd("start", "Iniciar o servidor em segundo plano", vec![]),
                cmd("restart", "Reiniciar o servidor em segundo plano", vec![]),
                cmd("status", "Mostrar o status do servidor em segundo plano", vec![]),
                cmd("stop", "Parar o servidor em segundo plano", vec![]),
                cmd("get", "Obter a configuração do serviço", vec![
                    arg("key", "key", "Configuração do serviço ou ambiente", ArgMode::Optional),
                    arg("name", "name", "Nome da variável de ambiente", ArgMode::Optional),
                ]),
                cmd("set", "Definir a configuração do serviço", vec![
                    arg("key", "key", "Configuração do serviço ou ambiente", ArgMode::Required),
                    arg("value", "value", "Valor da configuração ou nome da variável de ambiente", ArgMode::Required),
                    arg("nestedValue", "env-value", "Valor da variável de ambiente", ArgMode::Optional),
                ]),
                cmd("unset", "Limpar a configuração do serviço", vec![
                    arg("key", "key", "Configuração do serviço ou ambiente", ArgMode::Required),
                    arg("name", "name", "Nome da variável de ambiente", ArgMode::Optional),
                ]),
            ],
        ),
        cmd("reload", "Recarregar configuração", vec![]).globals(server_flags()),
        group(
            "machine",
            "Gerenciar máquinas remotas",
            vec![
                cmd("add", "Adicionar uma máquina e imprimir uma string de entrada única", vec![
                    arg("name", "name", "Nome da máquina", ArgMode::Required),
                    server_url_flag("Usar uma URL HTTP(S) externa na string de entrada"),
                    boolean("replace", "replace").desc("Substituir a chave de uma máquina já pareada").p(),
                ]),
                cmd("list", "Listar máquinas", vec![]),
                cmd("remove", "Remover uma máquina", vec![arg("name", "name", "Nome da máquina", ArgMode::Required)]),
                cmd("update", "Atualizar o worker de uma máquina", vec![
                    arg("name", "name", "Nome da máquina", ArgMode::Optional),
                    boolean("all", "all").desc("Atualizar todas as máquinas online").p(),
                    string("to", "to").desc("Versão do worker para atualizar, como 0.2.0 (padrão: a recomendada por este servidor)").p(),
                    boolean("force", "force").desc("Parar comandos em execução e encaminhamentos de porta em vez de esperar por eles").p(),
                    boolean("wait", "wait").desc("Esperar cada máquina reconectar na nova versão").p(),
                ]),
            ],
        )
        .globals(server_flags()),
        cmd("pair", "Imprimir links únicos para conectar um navegador ou aplicativo", vec![
            server_url_flag("Usar uma URL HTTP(S) externa nos links de pareamento"),
            boolean("remote", "remote")
                .desc("Parear pelo endereço remoto OpenTunnel, ativando o acesso remoto se necessário (expõe o servidor à internet)")
                .p(),
            boolean("yes", "yes")
                .alias("y")
                .desc("Aceitar expor o servidor à internet quando --remote ativar o acesso remoto pela primeira vez (obrigatório sem terminal interativo)")
                .p(),
        ]),
        cmd("serve", "Iniciar a API v2 e o servidor web", vec![
            string("hostname", "hostname").p(),
            flag("port", "port", Prim::Int(IntCheck::Between(0, 65_535)), Arity::Optional).p(),
            flag("cors", "cors", Prim::NonEmpty, Arity::Many { max: None })
                .desc("Origem CORS adicional permitida (repita para várias origens)")
                .p(),
            boolean("service", "service").p(),
            boolean("stdio", "stdio").p(),
        ]),
    ];
    root
}
