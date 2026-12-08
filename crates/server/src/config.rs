//! Configuration assembly: the one place the server reads its environment, once, in `main`.
//! The parsing is `tidegate_domain::config`'s, as pure functions of a lookup.

use tidegate_domain::config::{ConfigError, DatabaseConfig, ServerConfig, Variable};

/// The server's configuration, from the process's environment.
pub fn server_config() -> Result<ServerConfig, ConfigError> {
    tidegate_domain::config::server_config(&variable)
}

/// `PORT` alone, from the process's environment.
pub fn port_config() -> Result<u16, ConfigError> {
    tidegate_domain::config::port_config(&variable)
}

/// The database's configuration alone, from the process's environment.
pub fn database_config() -> Result<DatabaseConfig, ConfigError> {
    tidegate_domain::config::database_config(&variable)
}

/// One environment variable, as the process holds it. Read with `var_os`, so a value that isn't
/// Unicode is reported as that rather than as unset.
#[expect(
    clippy::disallowed_methods,
    reason = "configuration assembly is where the server reads its environment"
)]
fn variable(name: &str) -> Variable {
    match std::env::var_os(name) {
        None => Variable::Unset,
        Some(value) => match value.into_string() {
            Ok(text) => Variable::Set(text),
            Err(_) => Variable::NotUnicode,
        },
    }
}
