//! The load: a closed loop of concurrent callers, each sending its scenario's requests one after
//! another for the run's length, after a warm-up that fills the server's pool and statement
//! caches. Each request's latency is recorded from sending it to reading its whole answer.
//!
//! A closed loop measures what the server sustains at a given concurrency, which is what a
//! service waiting on each reservation before its vendor call sees: throughput is concurrency
//! over latency, so a sweep of concurrencies finds where latency starts to climb.
//!
//! Each caller picks an organization for each request by a Zipf distribution over the plan's
//! (its first the busiest), as a software service's tenants are: a few hot, most quiet. Callers spread over
//! the `--target`s, as a load balancer spreads connections over replicas.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eyre::{WrapErr, eyre};
use hdrhistogram::Histogram;
use serde::Serialize;
use serde_json::{Value, json};

use crate::measure::{self, Measured};
use crate::seed::{CUSTOMERS, OrgPlan, Plan, pick};

#[derive(clap::Args)]
pub struct Args {
    /// The server; repeat it for each replica.
    #[arg(long = "target", default_value = "http://localhost:8080")]
    targets: Vec<String>,
    /// The plan `seed` wrote.
    #[arg(long, default_value_os_t = crate::default_plan())]
    plan: PathBuf,
    /// What each caller sends.
    #[arg(long, value_enum)]
    scenario: Scenario,
    /// How unevenly requests fall on organizations: the Zipf exponent. 0 is even; at 1, with 200
    /// organizations, the busiest takes 17% of requests and the top ten half.
    #[arg(long, default_value_t = 1.0)]
    skew: f64,
    /// How many callers send at once.
    #[arg(long, default_value_t = 16)]
    concurrency: u32,
    /// How long to measure, in seconds, after the warm-up.
    #[arg(long, default_value_t = 20)]
    seconds: u64,
    /// How long to send before measuring, in seconds.
    #[arg(long, default_value_t = 5)]
    warmup: u64,
    /// Postgres, superuser, with `pg_stat_statements` loaded: what each statement cost, and the
    /// commits and WAL per request.
    #[arg(long)]
    database_url: Option<String>,
    /// A cgroup v2 `cpu.stat` to measure CPU from, as `name=path`, such as the server's and
    /// Postgres's containers'.
    #[arg(long = "cpu", value_parser = measure::parse_named)]
    cpu: Vec<(String, PathBuf)>,
    /// Free text kept with the result, such as the latency added to Postgres.
    #[arg(long, default_value = "")]
    label: String,
    /// Appends the result here, as one JSON line.
    #[arg(long)]
    out: Option<PathBuf>,
}

/// What each caller sends.
#[derive(Clone, Copy, Debug, clap::ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scenario {
    /// Nothing: what the replicas and Postgres spend with no requests, which is the
    /// reconciling job's passes over every budget.
    Idle,
    /// `GET /health`: the HTTP stack alone, asking nothing of Postgres.
    Health,
    /// `GET /meters`: finding the key and one small read, the least a tenant call does.
    Meters,
    /// `GET /budgets`: every budget of an organization, with its spend.
    Budgets,
    /// `GET /budgets/{id}`: one budget, with its spend.
    Budget,
    /// `POST /reservations`, spread over every organization, key, meter, and customer.
    Reserve,
    /// A reservation and then its settlement, spread the same way.
    ReserveSettle,
    /// `POST /reservations`, every one charging the same rows: one organization, one meter, one
    /// customer. The worst case for contention.
    ReserveHot,
    /// `POST /spend`: the past 30 days by day, by app and meter, as a dashboard asks.
    SpendMonth,
    /// A software service's mix: 80% of the time a reservation and its settlement, otherwise a
    /// read, as people's pages and agents make them: a budget (8%), the budgets (6%), the meters
    /// (5.5%), or a month's spend (0.5%) — about one read in nine requests.
    Saas,
}

/// What one caller needs, shared by all.
struct Shared {
    client: reqwest::Client,
    targets: Vec<String>,
    plan: Plan,
    zipf: Zipf,
    scenario: Scenario,
    /// Every request is recorded if it started from here...
    from: Instant,
    /// ...and finished by here, when the callers stop.
    until: Instant,
    /// Makes reservation ids unique to this run.
    nonce: u64,
}

/// One operation's tally: its latencies, in microseconds, and its answers by status.
struct Tally {
    latency: Histogram<u64>,
    statuses: BTreeMap<u16, u64>,
}

impl Tally {
    fn new() -> eyre::Result<Self> {
        Ok(Self {
            latency: Histogram::new_with_bounds(1, 120_000_000, 3)?,
            statuses: BTreeMap::new(),
        })
    }
}

/// Each operation's tally, by its name.
type Tallies = BTreeMap<&'static str, Tally>;

pub async fn run(args: Args) -> eyre::Result<()> {
    let plan: Plan = serde_json::from_slice(
        &std::fs::read(&args.plan).wrap_err_with(|| format!("reading {}", args.plan.display()))?,
    )?;
    if plan.orgs.is_empty() {
        return Err(eyre!("the plan has no organizations"));
    }
    let concurrency = usize::try_from(args.concurrency)?;
    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(concurrency)
        .tcp_nodelay(true)
        .timeout(Duration::from_secs(60))
        .build()?;
    let database = match &args.database_url {
        Some(url) => Some(measure::database(url).await?),
        None => None,
    };

    let started = now();
    let from = started + Duration::from_secs(args.warmup);
    let until = from + Duration::from_secs(args.seconds);
    let shared = Arc::new(Shared {
        client,
        targets: args
            .targets
            .iter()
            .map(|target| target.trim_end_matches('/').to_owned())
            .collect(),
        zipf: Zipf::new(plan.orgs.len(), args.skew),
        plan,
        scenario: args.scenario,
        from,
        until,
        nonce: nonce(),
    });
    let mut callers = tokio::task::JoinSet::new();
    for caller in 0..args.concurrency {
        callers.spawn(call(shared.clone(), u64::from(caller)));
    }

    tokio::time::sleep_until(from.into()).await;
    if let Some(pool) = &database {
        measure::reset_statements(pool).await?;
    }
    let before = measure::snapshot(&args.cpu, database.as_ref()).await?;
    tokio::time::sleep_until(until.into()).await;
    let after = measure::snapshot(&args.cpu, database.as_ref()).await?;
    let statements = match &database {
        Some(pool) => measure::statements(pool).await?,
        None => Vec::new(),
    };

    let mut tallies = Tallies::new();
    while let Some(done) = callers.join_next().await {
        for (op, tally) in done?? {
            match tallies.get_mut(op) {
                Some(total) => {
                    total.latency.add(&tally.latency)?;
                    for (status, count) in tally.statuses {
                        *total.statuses.entry(status).or_default() += count;
                    }
                }
                None => {
                    tallies.insert(op, tally);
                }
            }
        }
    }

    let result = report(&args, &tallies, &before, &after, statements);
    print(&result);
    if let Some(out) = &args.out {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(out)?;
        writeln!(file, "{}", serde_json::to_string(&result)?)?;
    }
    Ok(())
}

/// The time, which a load measures.
#[expect(
    clippy::disallowed_methods,
    reason = "measuring latency is this tool's job"
)]
fn now() -> Instant {
    Instant::now()
}

/// A number unique to this run, so its reservation ids are new even against a database that
/// earlier runs filled.
#[expect(
    clippy::disallowed_methods,
    reason = "the time makes the run's ids unique"
)]
fn nonce() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.subsec_nanos());
    mix(u64::from(std::process::id()) << 32 | u64::from(nanos))
}

/// One caller: sends its scenario's requests, to its replica, until the run ends.
async fn call(shared: Arc<Shared>, caller: u64) -> eyre::Result<Tallies> {
    let target = &shared.targets[pick(caller, shared.targets.len())];
    let caller_shared = Caller {
        shared: &shared,
        target,
    };
    let mut tallies = Tallies::new();
    let mut n = 0u64;
    while now() < shared.until {
        n += 1;
        let draw = mix(shared.nonce ^ (caller << 40) ^ n);
        let id = format!("load-{:x}-{caller}-{n}", shared.nonce);
        let scenario = match shared.scenario {
            Scenario::Saas => match draw % 1000 {
                0..800 => Scenario::ReserveSettle,
                800..880 => Scenario::Budget,
                880..940 => Scenario::Budgets,
                940..995 => Scenario::Meters,
                _ => Scenario::SpendMonth,
            },
            Scenario::Idle
            | Scenario::Health
            | Scenario::Meters
            | Scenario::Budgets
            | Scenario::Budget
            | Scenario::Reserve
            | Scenario::ReserveSettle
            | Scenario::ReserveHot
            | Scenario::SpendMonth => shared.scenario,
        };
        caller_shared.one(&mut tallies, scenario, &id, draw).await?;
    }
    Ok(tallies)
}

/// A caller's view: the run, and the replica it sends to.
struct Caller<'a> {
    shared: &'a Shared,
    target: &'a str,
}

impl Caller<'_> {
    /// Sends one round of `scenario`, as reservation `id` where it reserves.
    async fn one(
        &self,
        tallies: &mut Tallies,
        scenario: Scenario,
        id: &str,
        draw: u64,
    ) -> eyre::Result<()> {
        // Its own draw: `pick` reads the top bits, which the shifts below leave alone.
        let org = &self.shared.plan.orgs[self.shared.zipf.pick(mix(draw))];
        let key = key(org, draw);
        match scenario {
            Scenario::Idle => {
                tokio::time::sleep_until(self.shared.until.into()).await;
            }
            Scenario::Health => {
                self.send(tallies, "health", None, "/health", None).await?;
            }
            Scenario::Meters => {
                let path = format!("/tenants/{}/meters", org.id);
                self.send(tallies, "meters", key, &path, None).await?;
            }
            Scenario::Budgets => {
                let path = format!("/tenants/{}/budgets", org.id);
                self.send(tallies, "budgets", key, &path, None).await?;
            }
            Scenario::Budget => {
                let budget = &org.budgets[pick(draw >> 24, org.budgets.len())];
                let path = format!("/tenants/{}/budgets/{budget}", org.id);
                self.send(tallies, "budget", key, &path, None).await?;
            }
            Scenario::Reserve | Scenario::ReserveSettle => {
                let request = reservation(id, draw, &org.meters);
                let path = format!("/tenants/{}/reservations", org.id);
                let granted = self
                    .send(tallies, "reserve", key, &path, Some(&request))
                    .await?;
                if matches!(scenario, Scenario::ReserveSettle) && granted {
                    let settlement = json!({ "id": id, "quantities": actual(&request) });
                    let path = format!("/tenants/{}/settlements", org.id);
                    self.send(tallies, "settle", key, &path, Some(&settlement))
                        .await?;
                }
            }
            Scenario::ReserveHot => {
                // The busiest organization, its own key, its first meter, one customer: every
                // reservation charges the same spend rows.
                let org = &self.shared.plan.orgs[0];
                let request = json!({
                    "id": id,
                    "quantities": { org.meters[0].as_str(): 1 },
                    "labels": { "customer": "c0", "job": "interactive" },
                });
                let path = format!("/tenants/{}/reservations", org.id);
                let key = org.keys.last().map(String::as_str);
                self.send(tallies, "reserve", key, &path, Some(&request))
                    .await?;
            }
            Scenario::SpendMonth => {
                let path = format!("/tenants/{}/spend", org.id);
                self.send(tallies, "spend", key, &path, Some(&month_by_day()))
                    .await?;
            }
            Scenario::Saas => return Err(eyre!("the SaaS mix picks another scenario")),
        }
        Ok(())
    }

    /// Sends one request and records it, if it falls within the run, under `op`. Answers whether it
    /// succeeded.
    async fn send(
        &self,
        tallies: &mut Tallies,
        op: &'static str,
        key: Option<&str>,
        path: &str,
        body: Option<&Value>,
    ) -> eyre::Result<bool> {
        let shared = self.shared;
        let url = format!("{}{path}", self.target);
        let mut request = match body {
            Some(body) => shared.client.post(url).json(body),
            None => shared.client.get(url),
        };
        if let Some(key) = key {
            request = request.bearer_auth(key);
        }
        let sent = now();
        let (status, answered) = match request.send().await {
            Ok(response) => {
                let status = response.status().as_u16();
                // Reading the whole body is part of the latency.
                let read = response.bytes().await.is_ok();
                (if read { status } else { 0 }, now())
            }
            // A connection that failed: status 0.
            Err(_) => (0, now()),
        };
        if sent >= shared.from && answered <= shared.until {
            if !tallies.contains_key(op) {
                tallies.insert(op, Tally::new()?);
            }
            if let Some(tally) = tallies.get_mut(op) {
                let micros = u64::try_from(answered.duration_since(sent).as_micros())?;
                tally.latency.saturating_record(micros.max(1));
                *tally.statuses.entry(status).or_default() += 1;
            }
        }
        Ok((200..300).contains(&status))
    }
}

/// The organization's key a draw picks: one of its apps', or its own.
fn key(org: &OrgPlan, draw: u64) -> Option<&str> {
    org.keys
        .get(pick(draw >> 8, org.keys.len()))
        .map(String::as_str)
}

/// A reservation of one of `meters`, labelled with a customer and a kind of job.
pub fn reservation(id: &str, draw: u64, meters: &[String]) -> Value {
    let meter = meters[pick(draw >> 16, meters.len())].as_str();
    let quantity = 1 + (draw >> 20) % 5_000;
    let customer = format!("c{}", (draw >> 32) % CUSTOMERS);
    let job = if (draw >> 40).is_multiple_of(4) {
        "batch"
    } else {
        "interactive"
    };
    json!({
        "id": id,
        "quantities": { meter: quantity },
        "labels": { "customer": customer, "job": job },
    })
}

/// A spend query: the past 30 days, a period a day, by app and meter.
fn month_by_day() -> Value {
    #[expect(clippy::disallowed_methods, reason = "the report's range ends now")]
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let day = 86_400_000u128;
    let today = now - now % day + day;
    let boundaries = (0..=30u128)
        .map(|d| today - (30 - d) * day)
        .collect::<Vec<_>>();
    json!({
        "boundaries": boundaries,
        "groupBy": [{ "_tag": "App" }, { "_tag": "Meter" }],
    })
}

/// What a reservation actually used, a little under its estimate, as a settlement reports it,
/// so the settlement moves spend.
pub fn actual(request: &Value) -> Value {
    let quantities = request["quantities"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(meter, quantity)| {
            let quantity = quantity.as_u64().unwrap_or(1);
            (meter.clone(), json!((quantity * 9 / 10).max(1)))
        })
        .collect::<serde_json::Map<_, _>>();
    Value::Object(quantities)
}

/// A Zipf distribution over `n` ranks: rank `k` (from 0) is drawn in proportion to
/// `1 / (k + 1)^skew`.
pub struct Zipf {
    /// Each rank's cumulative share, the last 1.
    cumulative: Vec<f64>,
}

impl Zipf {
    pub fn new(n: usize, skew: f64) -> Self {
        let mut total = 0.0;
        let mut cumulative = (1..=n.max(1))
            .map(|rank| {
                total += 1.0 / f64::from(u32::try_from(rank).unwrap_or(u32::MAX)).powf(skew);
                total
            })
            .collect::<Vec<_>>();
        for share in &mut cumulative {
            *share /= total;
        }
        Self { cumulative }
    }

    /// The rank a uniform draw lands on.
    pub fn pick(&self, draw: u64) -> usize {
        // The draw's top 53 bits, as a fraction in [0, 1).
        let fraction = f64::from_bits(0x3ff0_0000_0000_0000 | (draw >> 12)) - 1.0;
        self.cumulative
            .partition_point(|&share| share <= fraction)
            .min(self.cumulative.len() - 1)
    }
}

/// A 64-bit mix (`SplitMix64`'s finalizer): cheap, well-spread draws from a counter, so each
/// caller needs no random number generator of its own.
pub fn mix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// What a run measured.
#[derive(Serialize)]
struct Report {
    label: String,
    scenario: Scenario,
    concurrency: u32,
    seconds: u64,
    /// Every request, per second.
    requests_per_second: f64,
    ops: BTreeMap<&'static str, OpReport>,
    #[serde(flatten)]
    measured: Measured,
}

/// One operation's throughput, latency in milliseconds, and answers by status.
#[derive(Serialize)]
struct OpReport {
    count: u64,
    per_second: f64,
    p50_ms: f64,
    p90_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    max_ms: f64,
    mean_ms: f64,
    statuses: BTreeMap<u16, u64>,
}

#[expect(
    clippy::cast_precision_loss,
    reason = "counts and microseconds far below 2^52"
)]
fn report(
    args: &Args,
    tallies: &Tallies,
    before: &measure::Snapshot,
    after: &measure::Snapshot,
    statements: Vec<measure::Statement>,
) -> Report {
    let seconds = args.seconds as f64;
    let ms = |micros: u64| micros as f64 / 1000.0;
    let ops = tallies
        .iter()
        .map(|(op, tally)| {
            let latency = &tally.latency;
            (
                *op,
                OpReport {
                    count: latency.len(),
                    per_second: latency.len() as f64 / seconds,
                    p50_ms: ms(latency.value_at_quantile(0.5)),
                    p90_ms: ms(latency.value_at_quantile(0.9)),
                    p95_ms: ms(latency.value_at_quantile(0.95)),
                    p99_ms: ms(latency.value_at_quantile(0.99)),
                    max_ms: ms(latency.max()),
                    mean_ms: latency.mean() / 1000.0,
                    statuses: tally.statuses.clone(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let requests = ops.values().map(|op| op.count).sum::<u64>();
    Report {
        label: args.label.clone(),
        scenario: args.scenario,
        concurrency: args.concurrency,
        seconds: args.seconds,
        requests_per_second: requests as f64 / seconds,
        measured: measure::compare(before, after, requests, args.seconds, statements),
        ops,
    }
}

fn print(report: &Report) {
    println!(
        "{:?} at {} callers{}: {:.0} requests/s",
        report.scenario,
        report.concurrency,
        if report.label.is_empty() {
            String::new()
        } else {
            format!(" ({})", report.label)
        },
        report.requests_per_second
    );
    for (op, r) in &report.ops {
        println!(
            "  {op:<8} {:>8.0}/s  p50 {:>7.2} ms  p90 {:>7.2} ms  p95 {:>7.2} ms  p99 {:>7.2} ms  max {:>8.2} ms  {:?}",
            r.per_second, r.p50_ms, r.p90_ms, r.p95_ms, r.p99_ms, r.max_ms, r.statuses
        );
    }
    measure::print(&report.measured);
}

#[cfg(test)]
mod tests {
    use super::{Zipf, mix};

    /// The organizations a run's draws pick, as `Caller::one` picks them: each one's share.
    fn shares(skew: f64) -> Vec<f64> {
        let zipf = Zipf::new(200, skew);
        let mut counts = vec![0u32; 200];
        let draws = 200_000u32;
        for n in 0..draws {
            counts[zipf.pick(mix(mix(u64::from(n))))] += 1;
        }
        counts
            .into_iter()
            .map(|count| f64::from(count) / f64::from(draws))
            .collect()
    }

    #[test]
    fn skewed_draws_give_the_busiest_organization_its_share_and_reach_them_all() {
        let shares = shares(1.0);
        assert!((0.16..0.18).contains(&shares[0]), "busiest: {}", shares[0]);
        let top_ten = shares[..10].iter().sum::<f64>();
        assert!((0.48..0.52).contains(&top_ten), "ten busiest: {top_ten}");
        assert!(shares.iter().all(|&share| share > 0.0));
    }

    #[test]
    fn even_draws_spread_over_every_organization() {
        let shares = shares(0.0);
        assert!(shares.iter().all(|&share| (0.004..0.006).contains(&share)));
    }
}
