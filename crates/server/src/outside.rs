//! Calls to other services: Google, GitHub, Slack, and whatever a deployment calls. Every one goes
//! through [`Outside`], which holds the server's one HTTP client and gives it to no one, so none
//! can keep a database slot from other calls while it waits for someone else's server
//! ([`crate::load::step_outside`]).

use axum::body::Bytes;
use axum::http::StatusCode;
use reqwest::RequestBuilder;
use snafu::Snafu;

use crate::load::step_outside;

/// The way to other services. Cheap to clone: every clone shares one client and its connections.
///
/// ```no_run
/// # async fn read(outside: &tidegate_server::outside::Outside) -> Result<(), Box<dyn std::error::Error>> {
/// let answer = outside
///     .call(|client| {
///         client
///             .post("https://api.example.com/v1/customers")
///             .bearer_auth("secret")
///             .header("x-api-version", "1")
///             .form(&[("name", "Acme")])
///     })
///     .await?;
/// if answer.status.is_success() {
///     let customer: serde_json::Value = serde_json::from_slice(&answer.body?)?;
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct Outside {
    client: reqwest::Client,
}

/// What another service answered.
#[derive(Debug)]
pub struct Answer {
    /// Its status, whatever it is.
    pub status: StatusCode,
    /// Its whole body, or why it couldn't be read, which a refusal known by its status alone may
    /// not care about.
    pub body: Result<Bytes, OutsideError>,
}

/// Why another service couldn't be reached, or its answer couldn't be read.
#[derive(Debug, Snafu)]
pub enum OutsideError {
    /// The call failed on its way there or back.
    #[snafu(transparent)]
    Failed {
        /// The failure.
        source: reqwest::Error,
    },
    /// The call wasn't made: the replica's requests have as many outside calls in flight as they
    /// may.
    #[snafu(display("this replica has too many calls to other services in flight"))]
    Full,
}

impl Outside {
    /// The way out through `client`, whose timeouts and redirect policy every call takes.
    pub fn new(client: reqwest::Client) -> Self {
        Self { client }
    }

    /// Sends the request `build` makes, and reads its whole answer.
    ///
    /// In a request that waited in the load gate, this gives the replica's slot to another call
    /// until the answer is in, then waits its turn for one again, so a handler must hold no
    /// connection or transaction across it. Of several made at once, the first to be answered takes
    /// the slot back, which the request then holds while it waits for the rest.
    pub async fn call(
        &self,
        build: impl FnOnce(&reqwest::Client) -> RequestBuilder,
    ) -> Result<Answer, OutsideError> {
        let request = build(&self.client);
        step_outside(async {
            let response = request.send().await?;
            Ok(Answer {
                status: response.status(),
                body: response.bytes().await.map_err(OutsideError::from),
            })
        })
        .await
        .unwrap_or(Err(OutsideError::Full))
    }
}
