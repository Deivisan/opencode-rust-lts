//! Session search (`sqlite_fts`, 2.4.1/2.4.5): an FTS5 index over session titles and message text that SQLite keeps
//! current with triggers, a one-time background build of existing history, and the `opencode.session.search` and
//! `opencode.session.read` Code Mode tools.

pub mod build;
pub mod index;
pub mod search;
pub mod tools;

/// The config plugin that starts the build (`opencode.config.session-search`).
pub const CONFIG_PLUGIN_ID: &str = "opencode.config.session-search";
