//! The server's configuration from its environment.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use tidegate_domain::config::{
    ConfigError, LoadConfig, MailConfig, MailFrom, MailTls, ServerConfig, Variable,
    database_config, server_config,
};

/// Every variable the server requires, set as a deploy would.
const REQUIRED: [(&str, &str); 4] = [
    (
        "DATABASE_URL",
        "postgres://tidegate@db.internal:5432/tidegate",
    ),
    ("PUBLIC_ORIGIN", "https://tidegate.example.com"),
    ("GOOGLE_CLIENT_ID", "1234-abc.apps.googleusercontent.com"),
    ("GOOGLE_CLIENT_SECRET", "GOCSPX-secret"),
];

/// An environment of `REQUIRED` with `changes` over it.
fn env(changes: &[(&str, &str)]) -> HashMap<String, Variable> {
    let mut env: HashMap<String, Variable> = REQUIRED
        .iter()
        .map(|(name, value)| ((*name).to_owned(), Variable::Set((*value).to_owned())))
        .collect();
    for (name, value) in changes {
        env.insert((*name).to_owned(), Variable::Set((*value).to_owned()));
    }
    env
}

fn config(env: &HashMap<String, Variable>) -> Result<ServerConfig, ConfigError> {
    server_config(&|name| env.get(name).cloned().unwrap_or(Variable::Unset))
}

fn accept(env: &HashMap<String, Variable>) -> ServerConfig {
    config(env).unwrap_or_else(|error| panic!("expected the environment to be accepted: {error}"))
}

/// The message the environment is refused with.
fn refusal(env: &HashMap<String, Variable>) -> String {
    match config(env) {
        Ok(config) => panic!("expected a refusal, but got {config:?}"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn defaults_every_optional_setting() {
    let config = accept(&env(&[]));
    assert_eq!(config.port, 8080);
    assert_eq!(
        config.database.url,
        "postgres://tidegate@db.internal:5432/tidegate"
    );
    assert_eq!(config.database.pool_size, 10);
    assert_eq!(config.database.timeout, Duration::from_secs(5));
    assert_eq!(config.origin.as_str(), "https://tidegate.example.com");
    assert_eq!(
        config.identity.client_id,
        "1234-abc.apps.googleusercontent.com"
    );
    assert_eq!(config.identity.client_secret, "GOCSPX-secret");
    assert_eq!(
        config.identity.token_endpoint.as_str(),
        "https://oauth2.googleapis.com/token"
    );
    // GitHub is off unless a deploy configures it.
    assert!(config.github.is_none());
    assert_eq!(config.shutdown_drain, Duration::from_secs(5));
    assert_eq!(config.shutdown_timeout, Duration::from_secs(20));
    assert_eq!(config.client_dir, None);
    // A third of the pool a caller and per IP, five seconds a call, and no proxy's header trusted.
    assert_eq!(
        config.load,
        LoadConfig {
            per_caller: 4,
            per_ip: 4,
            budget: Duration::from_secs(5),
            proxy_hops: 0,
        }
    );
}

#[test]
fn gives_each_caller_a_third_of_the_pool_it_is_given_unless_told() {
    let per_caller = |pool: &str| {
        accept(&env(&[("DATABASE_POOL_SIZE", pool)]))
            .load
            .per_caller
    };
    assert_eq!(per_caller("1"), 1);
    assert_eq!(per_caller("4"), 2);
    assert_eq!(per_caller("30"), 10);
    let config = accept(&env(&[
        ("DATABASE_POOL_SIZE", "30"),
        ("LOAD_PER_CALLER", "2"),
    ]));
    assert_eq!(config.load.per_caller, 2);
    assert_eq!(config.load.per_ip, 2);
    let shared_egress = accept(&env(&[
        ("DATABASE_POOL_SIZE", "30"),
        ("LOAD_PER_CALLER", "2"),
        ("LOAD_PER_IP", "8"),
    ]));
    assert_eq!(shared_egress.load.per_caller, 2);
    assert_eq!(shared_egress.load.per_ip, 8);
}

/// GitHub's OAuth App, as a deploy sets it.
const GITHUB: [(&str, &str); 2] = [
    ("GITHUB_CLIENT_ID", "Ov23liAbCdEf"),
    ("GITHUB_CLIENT_SECRET", "0123456789abcdef"),
];

#[test]
fn turns_github_on_when_its_client_is_configured() {
    let config = accept(&env(&GITHUB));
    let github = config.github.expect("GitHub is on");
    assert_eq!(github.client_id, "Ov23liAbCdEf");
    assert_eq!(github.client_secret, "0123456789abcdef");
    assert_eq!(
        github.authorization_endpoint.as_str(),
        "https://github.com/login/oauth/authorize"
    );
    assert_eq!(
        github.token_endpoint.as_str(),
        "https://github.com/login/oauth/access_token"
    );
    assert_eq!(github.user_endpoint.as_str(), "https://api.github.com/user");
    // Its `Debug` never shows the secret.
    assert!(!format!("{github:?}").contains("0123456789abcdef"));
}

#[test]
fn refuses_half_a_github_client_rather_than_turning_it_off() {
    assert_eq!(
        refusal(&env(&[GITHUB[0]])),
        "The environment is not a valid configuration:\n- GITHUB_CLIENT_SECRET is not set, though GITHUB_CLIENT_ID is"
    );
    assert_eq!(
        refusal(&env(&[GITHUB[1]])),
        "The environment is not a valid configuration:\n- GITHUB_CLIENT_ID is not set, though GITHUB_CLIENT_SECRET is"
    );
    assert_eq!(
        refusal(&env(&[
            ("GITHUB_CLIENT_ID", "has spaces"),
            ("GITHUB_CLIENT_SECRET", "and\ttabs"),
        ])),
        [
            "The environment is not a valid configuration:",
            "- GITHUB_CLIENT_ID is not a single word, with no spaces",
            "- GITHUB_CLIENT_SECRET is not a single word, with no spaces",
        ]
        .join("\n")
    );
    // A value that isn't Unicode is that problem alone, not a missing partner too.
    let mut env = env(&[GITHUB[1]]);
    env.insert("GITHUB_CLIENT_ID".to_owned(), Variable::NotUnicode);
    assert_eq!(
        refusal(&env),
        "The environment is not a valid configuration:\n- GITHUB_CLIENT_ID is not valid Unicode"
    );
    // Empty is unset, as for every variable.
    let config = accept(&self::env(&[
        ("GITHUB_CLIENT_ID", ""),
        ("GITHUB_CLIENT_SECRET", ""),
    ]));
    assert!(config.github.is_none());
}

#[test]
fn reads_every_setting_it_is_given() {
    let config = accept(&env(&[
        ("PORT", "3000"),
        ("DATABASE_POOL_SIZE", "25"),
        ("DATABASE_TIMEOUT_MS", " 2000 "),
        ("SHUTDOWN_DRAIN_MS", "0"),
        ("SHUTDOWN_TIMEOUT_MS", "1000"),
        ("CLIENT_DIR", "/app/client"),
        ("LOAD_PER_CALLER", "3"),
        ("LOAD_PER_IP", "6"),
        ("LOAD_BUDGET_MS", "2500"),
        ("TRUSTED_PROXY_HOPS", "1"),
    ]));
    assert_eq!(
        config.load,
        LoadConfig {
            per_caller: 3,
            per_ip: 6,
            budget: Duration::from_millis(2500),
            proxy_hops: 1,
        }
    );
    assert_eq!(config.port, 3000);
    assert_eq!(config.database.pool_size, 25);
    assert_eq!(config.database.timeout, Duration::from_secs(2));
    assert_eq!(config.shutdown_drain, Duration::ZERO);
    assert_eq!(config.shutdown_timeout, Duration::from_secs(1));
    assert_eq!(config.client_dir, Some(PathBuf::from("/app/client")));
}

#[test]
fn treats_an_empty_variable_as_unset() {
    let config = accept(&env(&[
        ("PORT", ""),
        ("CLIENT_DIR", ""),
        ("IDENTITY_PROVIDER_ORIGIN", ""),
    ]));
    assert_eq!(config.port, 8080);
    assert_eq!(config.client_dir, None);
    assert_eq!(config.identity.issuers[0], "https://accounts.google.com");
}

#[test]
fn names_every_missing_variable_at_once() {
    assert_eq!(
        refusal(&HashMap::new()),
        [
            "The environment is not a valid configuration:",
            "- DATABASE_URL is not set",
            "- PUBLIC_ORIGIN is not set",
            "- GOOGLE_CLIENT_ID is not set",
            "- GOOGLE_CLIENT_SECRET is not set",
        ]
        .join("\n")
    );
}

#[test]
fn names_every_malformed_variable_at_once_in_the_order_read() {
    let message = refusal(&env(&[
        ("PORT", "80.5"),
        ("DATABASE_URL", "mysql://db/tidegate"),
        ("DATABASE_POOL_SIZE", "0"),
        ("DATABASE_TIMEOUT_MS", "1e3"),
        ("LOAD_PER_CALLER", "0"),
        ("LOAD_PER_IP", "1001"),
        ("LOAD_BUDGET_MS", "50"),
        ("TRUSTED_PROXY_HOPS", "-1"),
        ("GOOGLE_CLIENT_ID", "not-a-google-client"),
        ("GOOGLE_CLIENT_SECRET", "has spaces"),
        ("SHUTDOWN_DRAIN_MS", "0x10"),
        ("SHUTDOWN_TIMEOUT_MS", "soon"),
        ("IDENTITY_PROVIDER_ORIGIN", "https://accounts.example.com"),
    ]));
    let names: Vec<&str> = message
        .lines()
        .skip(1)
        .map(|line| {
            line.strip_prefix("- ")
                .and_then(|problem| problem.split_once(" is not "))
                .map_or_else(
                    || panic!("unexpected line {line:?} in {message}"),
                    |(name, _)| name,
                )
        })
        .collect();
    assert_eq!(
        names,
        [
            "PORT",
            "DATABASE_URL",
            "DATABASE_POOL_SIZE",
            "DATABASE_TIMEOUT_MS",
            "LOAD_PER_CALLER",
            "LOAD_PER_IP",
            "LOAD_BUDGET_MS",
            "TRUSTED_PROXY_HOPS",
            "GOOGLE_CLIENT_ID",
            "GOOGLE_CLIENT_SECRET",
            "SHUTDOWN_DRAIN_MS",
            "SHUTDOWN_TIMEOUT_MS",
            "IDENTITY_PROVIDER_ORIGIN",
        ],
        "{message}"
    );
    assert!(
        message.contains("- PORT is not a whole number from 1 to 65535"),
        "{message}"
    );
}

#[test]
fn refuses_a_public_origin_that_is_not_just_an_origin() {
    for origin in [
        "https://tidegate.example.com/app",
        "https://tidegate.example.com/",
        "tidegate.example.com",
        "https://tidegate.example.com?x=1",
        "https://TIDEGATE.example.com",
        "https://tidegate.example.com:443",
    ] {
        assert_eq!(
            refusal(&env(&[("PUBLIC_ORIGIN", origin)])),
            "The environment is not a valid configuration:\n- PUBLIC_ORIGIN is not an origin, such as https://tidegate.example.com",
            "{origin}"
        );
    }
    let config = accept(&env(&[("PUBLIC_ORIGIN", "http://localhost:8080")]));
    assert_eq!(config.origin.as_str(), "http://localhost:8080");
}

#[test]
fn names_a_variable_that_is_not_unicode_rather_than_calling_it_unset() {
    let mut env = env(&[]);
    env.insert("PUBLIC_ORIGIN".to_owned(), Variable::NotUnicode);
    env.insert("CLIENT_DIR".to_owned(), Variable::NotUnicode);
    assert_eq!(
        refusal(&env),
        "The environment is not a valid configuration:\n- PUBLIC_ORIGIN is not valid Unicode\n- CLIENT_DIR is not valid Unicode"
    );
}

/// The public origin of a server reached only on this machine, as in development and tests.
const LOCAL: (&str, &str) = ("PUBLIC_ORIGIN", "http://localhost:8080");

#[test]
fn points_sign_in_at_a_stand_in_on_this_machine() {
    let config = accept(&env(&[
        LOCAL,
        ("IDENTITY_PROVIDER_ORIGIN", "http://127.0.0.1:9000"),
    ]));
    assert_eq!(
        config.identity.authorization_endpoint.as_str(),
        "http://127.0.0.1:9000/authorize"
    );
    assert_eq!(
        config.identity.token_endpoint.as_str(),
        "http://127.0.0.1:9000/token"
    );
    assert_eq!(config.identity.issuers, ["http://127.0.0.1:9000"]);
    // The stand-in takes the client the deploy names, as Google would.
    assert_eq!(
        config.identity.client_id,
        "1234-abc.apps.googleusercontent.com"
    );

    for origin in ["http://localhost:9000", "http://[::1]:9000"] {
        let config = accept(&env(&[LOCAL, ("IDENTITY_PROVIDER_ORIGIN", origin)]));
        assert_eq!(config.identity.issuers, [origin]);
    }
    // GitHub stays off unless its client is configured, stand-in or not.
    assert!(config.github.is_none());
}

#[test]
fn points_github_at_the_same_stand_in() {
    let config = accept(&env(&[
        LOCAL,
        ("IDENTITY_PROVIDER_ORIGIN", "http://127.0.0.1:9000"),
        GITHUB[0],
        GITHUB[1],
    ]));
    let github = config.github.expect("GitHub is on");
    assert_eq!(
        github.authorization_endpoint.as_str(),
        "http://127.0.0.1:9000/login/oauth/authorize"
    );
    assert_eq!(
        github.token_endpoint.as_str(),
        "http://127.0.0.1:9000/login/oauth/access_token"
    );
    assert_eq!(github.user_endpoint.as_str(), "http://127.0.0.1:9000/user");
    assert_eq!(github.client_id, "Ov23liAbCdEf");
}

#[test]
fn refuses_a_stand_in_for_a_server_people_reach_from_elsewhere() {
    for public in ["https://tidegate.example.com", "http://10.0.0.5:8080"] {
        assert_eq!(
            refusal(&env(&[
                ("PUBLIC_ORIGIN", public),
                ("IDENTITY_PROVIDER_ORIGIN", "http://127.0.0.1:9000"),
            ])),
            "The environment is not a valid configuration:\n- IDENTITY_PROVIDER_ORIGIN is not allowed unless PUBLIC_ORIGIN is a loopback origin too",
            "{public}"
        );
    }
}

#[test]
fn refuses_a_stand_in_anywhere_but_this_machine() {
    for origin in [
        "https://accounts.google.com",
        "http://10.0.0.5:9000",
        "http://localhost.example.com:9000",
        "http://127.0.0.1:9000/",
        "not an origin",
    ] {
        assert_eq!(
            refusal(&env(&[LOCAL, ("IDENTITY_PROVIDER_ORIGIN", origin)])),
            "The environment is not a valid configuration:\n- IDENTITY_PROVIDER_ORIGIN is not a loopback origin, such as http://127.0.0.1:9000",
            "{origin}"
        );
    }
}

#[test]
fn database_config_needs_only_the_database() {
    let env: HashMap<&str, Variable> = HashMap::from([(
        "DATABASE_URL",
        Variable::Set("postgresql://db/tidegate".to_owned()),
    )]);
    let database = database_config(&|name| env.get(name).cloned().unwrap_or(Variable::Unset))
        .expect("the database's configuration");
    assert_eq!(database.url, "postgresql://db/tidegate");
    assert_eq!(database.pool_size, 10);
    assert_eq!(database.timeout, Duration::from_secs(5));
    // Its `Debug` never shows the URL, which may hold a password.
    assert!(!format!("{database:?}").contains("postgresql://"));

    let refused = database_config(&|_| Variable::Unset).expect_err("no database URL");
    assert_eq!(
        refused.to_string(),
        "The environment is not a valid configuration:\n- DATABASE_URL is not set"
    );
}

#[test]
fn sends_no_mail_unless_an_smtp_server_is_configured() {
    assert_eq!(accept(&env(&[])).mail, None);
    assert_eq!(accept(&env(&[("SMTP_HOST", "")])).mail, None);
}

/// An SMTP server as a deploy sets it, credentials and all.
const SMTP: [(&str, &str); 5] = [
    ("SMTP_HOST", "email-smtp.us-west-1.amazonaws.com"),
    ("SMTP_PORT", "587"),
    ("SMTP_USERNAME", "AKIA123"),
    ("SMTP_PASSWORD", "s3cret"),
    ("MAIL_FROM", "Tidegate <noreply@tidegate.example.com>"),
];

#[test]
fn mail_off_sends_none_though_the_smtp_server_is_configured() {
    let with = |mail: &str| {
        let mut all = SMTP.to_vec();
        all.push(("MAIL", mail));
        env(&all)
    };
    assert_eq!(accept(&with("off")).mail, None);
    assert!(accept(&with("on")).mail.is_some());
    assert!(accept(&env(&SMTP)).mail.is_some());
    // Off with no SMTP server at all is just off.
    assert_eq!(accept(&env(&[("MAIL", "off")])).mail, None);
}

#[test]
fn checks_the_smtp_server_while_mail_is_off_and_refuses_mail_on_without_one() {
    // Turned off, a broken SMTP server still stops the process, so turning mail back on can't
    // be what finds it broken.
    assert_eq!(
        refusal(&env(&[("MAIL", "off"), ("SMTP_HOST", "smtp.example.com")])),
        "The environment is not a valid configuration:\n- MAIL_FROM is not set, though SMTP_HOST is"
    );
    assert_eq!(
        refusal(&env(&[("MAIL", "on")])),
        "The environment is not a valid configuration:\n- SMTP_HOST is not set, though MAIL is on"
    );
    assert_eq!(
        refusal(&env(&[("MAIL", "no")])),
        "The environment is not a valid configuration:\n- MAIL is not on or off"
    );
}

#[test]
fn reads_the_smtp_server_with_defaults_by_how_it_is_secured() {
    let mail = |changes: &[(&str, &str)]| {
        let mut all = vec![
            ("SMTP_HOST", "email-smtp.us-east-1.amazonaws.com"),
            ("MAIL_FROM", "Tidegate <alerts@tidegate.example.com>"),
        ];
        all.extend_from_slice(changes);
        accept(&env(&all)).mail.expect("mail is on")
    };
    let starttls = mail(&[("SMTP_USERNAME", "AKIA123"), ("SMTP_PASSWORD", "s3cret")]);
    assert_eq!(
        starttls,
        MailConfig {
            host: "email-smtp.us-east-1.amazonaws.com".to_owned(),
            port: 587,
            tls: MailTls::StartTls,
            credentials: Some(("AKIA123".to_owned(), "s3cret".to_owned())),
            from: MailFrom {
                name: Some("Tidegate".to_owned()),
                user: "alerts".to_owned(),
                domain: "tidegate.example.com".to_owned(),
            },
        }
    );
    // The password is a secret: its debug form hides it.
    let debug = format!("{starttls:?}");
    assert!(
        !debug.contains("s3cret") && debug.contains("AKIA123"),
        "{debug}"
    );
    assert_eq!(
        (
            mail(&[("SMTP_TLS", "tls")]).port,
            mail(&[("SMTP_TLS", "tls")]).tls
        ),
        (465, MailTls::Tls)
    );
    let local = mail(&[
        ("SMTP_TLS", "none"),
        ("SMTP_PORT", "1025"),
        ("MAIL_FROM", "alerts@localhost"),
    ]);
    assert_eq!(
        (local.port, local.tls, local.credentials),
        (1025, MailTls::None, None)
    );
    assert_eq!(
        local.from,
        MailFrom {
            name: None,
            user: "alerts".to_owned(),
            domain: "localhost".to_owned(),
        }
    );
}

#[test]
fn names_every_problem_with_the_mails_variables() {
    // Any of them without the host is a deploy that forgot it, not one that wants no mail.
    assert_eq!(
        refusal(&env(&[
            ("SMTP_PORT", "587"),
            ("MAIL_FROM", "alerts@example.com")
        ])),
        [
            "The environment is not a valid configuration:",
            "- SMTP_PORT is set, though SMTP_HOST is not",
            "- MAIL_FROM is set, though SMTP_HOST is not",
        ]
        .join("\n")
    );
    assert_eq!(
        refusal(&env(&[
            ("SMTP_HOST", "smtp.example.com"),
            ("SMTP_TLS", "ssl"),
            ("SMTP_PORT", "70000"),
            ("SMTP_USERNAME", "user"),
        ])),
        [
            "The environment is not a valid configuration:",
            "- SMTP_TLS is not starttls, tls, or none",
            "- SMTP_PORT is not a whole number from 1 to 65535",
            "- SMTP_PASSWORD is not set, though SMTP_USERNAME is",
            "- MAIL_FROM is not set, though SMTP_HOST is",
        ]
        .join("\n")
    );
    // Credentials over a plain connection would cross the network in the clear.
    assert_eq!(
        refusal(&env(&[
            ("SMTP_HOST", "smtp.example.com"),
            ("SMTP_TLS", "none"),
            ("SMTP_USERNAME", "user"),
            ("SMTP_PASSWORD", "password"),
            ("MAIL_FROM", "alerts@example.com"),
        ])),
        "The environment is not a valid configuration:\n- SMTP_USERNAME and SMTP_PASSWORD are \
         set, though SMTP_TLS is none, which would send them unencrypted: use starttls or tls, or \
         no credentials"
    );
    for from in [
        "alerts",
        "alerts@",
        "@example.com",
        "a b@example.com",
        "Tidegate <alerts@example.com",
        "\"Tide\" <alerts@example.com>",
    ] {
        assert_eq!(
            refusal(&env(&[
                ("SMTP_HOST", "smtp.example.com"),
                ("MAIL_FROM", from)
            ])),
            "The environment is not a valid configuration:\n- MAIL_FROM is not an address, such \
             as Tidegate <alerts@tidegate.example.com>",
            "{from}"
        );
    }
}

/// Tidegate's Slack app, as a deploy sets it.
const SLACK: [(&str, &str); 2] = [
    ("SLACK_CLIENT_ID", "1234.5678"),
    ("SLACK_CLIENT_SECRET", "0123456789abcdef"),
];

#[test]
fn turns_slack_on_when_its_app_is_configured_and_refuses_half_of_one() {
    let slack = accept(&env(&SLACK)).slack.expect("Slack is on");
    assert_eq!(slack.client_id, "1234.5678");
    assert_eq!(
        slack.authorization_endpoint.as_str(),
        "https://slack.com/oauth/v2/authorize"
    );
    assert_eq!(
        slack.token_endpoint.as_str(),
        "https://slack.com/api/oauth.v2.access"
    );
    assert_eq!(slack.webhook_prefix, "https://hooks.slack.com/");
    assert!(!format!("{slack:?}").contains("0123456789abcdef"));

    assert!(accept(&env(&[])).slack.is_none());
    assert_eq!(
        refusal(&env(&[SLACK[0]])),
        "The environment is not a valid configuration:\n- SLACK_CLIENT_SECRET is not set, though SLACK_CLIENT_ID is"
    );
}

#[test]
fn points_slack_at_the_same_stand_in() {
    let config = accept(&env(&[
        LOCAL,
        ("IDENTITY_PROVIDER_ORIGIN", "http://127.0.0.1:9000"),
        SLACK[0],
        SLACK[1],
    ]));
    let slack = config.slack.expect("Slack is on");
    assert_eq!(
        slack.authorization_endpoint.as_str(),
        "http://127.0.0.1:9000/slack/oauth/v2/authorize"
    );
    assert_eq!(
        slack.token_endpoint.as_str(),
        "http://127.0.0.1:9000/slack/api/oauth.v2.access"
    );
    assert_eq!(slack.webhook_prefix, "http://127.0.0.1:9000/slack/hooks/");
}

/// The GitHub App, as a deploy sets it.
fn github_app_env() -> Vec<(&'static str, String)> {
    vec![
        ("GITHUB_APP_ID", " 1234 ".to_owned()),
        ("GITHUB_APP_SLUG", "tidegate".to_owned()),
        (
            "GITHUB_APP_PRIVATE_KEY",
            crate::domain_github_app::app_key().0.clone(),
        ),
        ("GITHUB_APP_WEBHOOK_SECRET", "the-webhook-secret".to_owned()),
    ]
}

fn with(variables: &[(&'static str, String)]) -> HashMap<String, Variable> {
    let pairs: Vec<(&str, &str)> = variables
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    env(&pairs)
}

#[test]
fn turns_the_github_app_on_when_all_of_it_is_configured() {
    let app = accept(&with(&github_app_env()))
        .github_app
        .expect("the App is on");
    assert_eq!(app.id.as_i64(), 1234);
    assert_eq!(app.slug, "tidegate");
    assert_eq!(app.api.as_str(), "https://api.github.com/");
    // Its `Debug` shows neither its key nor its secret.
    let debug = format!("{app:?}");
    assert!(!debug.contains("the-webhook-secret"), "{debug}");
    assert!(!debug.contains("PRIVATE KEY"), "{debug}");
    // Off when none of it is set.
    assert!(accept(&env(&[])).github_app.is_none());
}

#[test]
fn points_the_github_app_at_the_dev_stand_in_when_there_is_one() {
    let mut variables = github_app_env();
    variables.push(("PUBLIC_ORIGIN", "http://localhost:5173".to_owned()));
    variables.push((
        "IDENTITY_PROVIDER_ORIGIN",
        "http://localhost:5174".to_owned(),
    ));
    let app = accept(&with(&variables)).github_app.unwrap();
    assert_eq!(app.api.as_str(), "http://localhost:5174/github-app/");
}

#[test]
fn refuses_part_of_a_github_app_or_a_wrong_value_rather_than_turning_it_off() {
    let mut half = github_app_env();
    half.truncate(2);
    assert_eq!(
        refusal(&with(&half)),
        [
            "The environment is not a valid configuration:",
            "- GITHUB_APP_PRIVATE_KEY is not set, though another GITHUB_APP_ variable is",
            "- GITHUB_APP_WEBHOOK_SECRET is not set, though another GITHUB_APP_ variable is",
        ]
        .join("\n")
    );
    let wrong = [
        ("GITHUB_APP_ID", "app-1234".to_owned()),
        ("GITHUB_APP_SLUG", "Tidegate App".to_owned()),
        ("GITHUB_APP_PRIVATE_KEY", "not a key".to_owned()),
        ("GITHUB_APP_WEBHOOK_SECRET", "has spaces".to_owned()),
    ];
    assert_eq!(
        refusal(&with(&wrong)),
        [
            "The environment is not a valid configuration:",
            "- GITHUB_APP_ID is not a GitHub App's id, a whole number",
            "- GITHUB_APP_SLUG is not a GitHub App's slug, such as tidegate: lowercase letters, digits, and '-'",
            "- GITHUB_APP_PRIVATE_KEY is not a PEM private key, as GitHub issues it",
            "- GITHUB_APP_WEBHOOK_SECRET is not a single word, with no spaces",
        ]
        .join("\n")
    );
}
