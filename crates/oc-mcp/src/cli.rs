//! User-visible strings of `opencode mcp list/add/auth/logout`
//! (`packages/cli/src/commands/handlers/mcp/*.ts`, spec 01 §3.9-3.11).

use crate::types::{ServerInfo, Status};

pub const MCP_DESCRIPTION: &str = "Gerenciar servidores MCP (Model Context Protocol)";
pub const LIST_DESCRIPTION: &str = "Listar servidores MCP configurados e seu status";
pub const ADD_DESCRIPTION: &str = "Adicionar um servidor MCP à sua configuração";
pub const AUTH_DESCRIPTION: &str = "Autenticar em um servidor MCP remoto com OAuth";
pub const LOGOUT_DESCRIPTION: &str = "Remover credenciais OAuth salvas de um servidor MCP";

pub const NO_SERVERS: &str = "Nenhum servidor MCP configurado";
pub const ADD_BOTH: &str = "Informe --url <url> ou um comando após --, não ambos";
pub const ADD_NEITHER: &str = "Informe --url <url> ou um comando após --";
pub const ADD_ENV_REMOTE: &str = "--env só é válido para servidores MCP locais";
pub const ADD_HEADER_LOCAL: &str = "--header só é válido para servidores MCP remotos";
pub const AUTH_NEEDS_NAME: &str = "Informe o nome de um servidor MCP ao rodar sem terminal interativo";
pub const AUTH_INTRO: &str = "Autenticar um servidor MCP";
pub const AUTH_NONE: &str = "Nenhum servidor MCP com OAuth configurado";
pub const AUTH_NONE_HINT: &str =
    "Servidores MCP remotos suportam OAuth por padrão. Adicione um com `opencode mcp add` ou no opencode.json:";
pub const AUTH_NONE_EXAMPLE: &str = "  \"mcp\": {\n    \"servers\": {\n      \"my-server\": {\n        \"type\": \"remote\",\n        \"url\": \"https://example.com/mcp\"\n      }\n    }\n  }";

pub fn invalid_url(url: &str) -> String {
    format!("URL inválida: {url}")
}

pub fn added(name: &str, path: &str) -> String {
    format!("Servidor MCP \"{name}\" adicionado a {path}")
}

pub fn not_found(name: &str) -> String {
    format!("Servidor MCP não encontrado: {name}")
}

pub fn not_oauth_capable(name: &str) -> String {
    format!("O servidor MCP \"{name}\" não é um servidor remoto com OAuth")
}

pub fn expired_credentials(name: &str) -> String {
    format!("{name} tem credenciais expiradas. Reautenticando...")
}

pub fn reauthenticate_confirm(name: &str) -> String {
    format!("{name} já tem credenciais válidas. Reautenticar?")
}

pub fn no_credentials(name: &str) -> String {
    format!("Nenhuma credencial salva para {name}")
}

pub fn removed_credentials(name: &str) -> String {
    format!("Credenciais OAuth removidas de {name}")
}

/// `(icon, description)` for one status in `mcp list`.
pub fn status_line_parts(status: &Status) -> (&'static str, String) {
    match status {
        Status::Connected => ("✓", "conectado".into()),
        Status::NeedsAuth { .. } => ("⚠", "precisa de autenticação".into()),
        Status::Failed { error } => ("✗", format!("falhou: {error}")),
        other => ("○", other.as_str().into()),
    }
}

/// The `mcp list` output (without trailing newline): servers sorted by name, names padded to
/// the widest.
pub fn format_list(servers: &[ServerInfo]) -> String {
    if servers.is_empty() {
        return NO_SERVERS.to_string();
    }
    let mut servers = servers.to_vec();
    servers.sort_by(|a, b| crate::manager::locale_cmp(&a.name, &b.name));
    let width = servers.iter().map(|s| s.name.encode_utf16().count()).max().unwrap_or(0);
    servers
        .iter()
        .map(|s| {
            let (icon, description) = status_line_parts(&s.status);
            let pad = width - s.name.encode_utf16().count();
            format!("{icon} {}{}  {description}", s.name, " ".repeat(pad))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_format() {
        let servers = vec![
            ServerInfo { name: "zeta".into(), status: Status::failed("boom"), title: None, integration_id: None },
            ServerInfo { name: "a".into(), status: Status::Connected, title: None, integration_id: None },
            ServerInfo { name: "mid".into(), status: Status::needs_auth("x"), title: None, integration_id: None },
            ServerInfo { name: "off".into(), status: Status::Disabled, title: None, integration_id: None },
        ];
        assert_eq!(
            format_list(&servers),
            "✓ a     conectado\n⚠ mid   precisa de autenticação\n○ off   disabled\n✗ zeta  falhou: boom"
        );
        assert_eq!(format_list(&[]), "Nenhum servidor MCP configurado");
    }
}
