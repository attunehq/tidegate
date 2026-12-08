//! What every organization has from Tidegate: meters for the most used usage-priced APIs, and
//! list prices for some of them.
//!
//! The meters are each organization's own, defined in its name (`Actor::Deployment`, labeled
//! `Tidegate`). They come in revisions, only ever appended. An organization is given every
//! revision when it is made (`tidegate_store::accounts::create_organization`), and `tidegate
//! migrate` gives every organization each revision made since
//! (`tidegate_store::accounts::give_defaults`), which records how many it has had
//! (`tenants.defaults`). So revising the meters means appending a revision, and everyone gets it;
//! an organization that removed a meter of an earlier revision never gets it back, and one that
//! already has a meter with a revision's id keeps its own.
//!
//! The prices are not copied into any organization: they are the deployment's, which `tidegate
//! migrate` writes to `default_prices` on every deploy (`tidegate_store::defaults`), and they
//! price a default meter for every organization that has it as defined here, until the first of
//! the organization's own prices for it (DESIGN.md, "Model"). So changing a default price is
//! editing [`PRICES`] and deploying: a vendor's new price is a new row, starting when it does; a
//! wrong one is corrected in place. A row is never removed, since budgets in micro-dollars count
//! spend at them, which `migrate` refuses.
//!
//! Each meter is counted in the vendor's own unit, which its id ends with (tokens, characters,
//! seconds, minutes, requests, credits). A model's prices differ by model and by kind of token, so
//! a model provider's meters are one for each model and kind; the models are each vendor's
//! current ones when the revision was made. The vendor meter is the vendor's own name for what it
//! bills, as its pricing page and bills put it, so a meter can be matched to a bill.
//!
//! Prices come only for a meter whose vendor publishes one pay-as-you-go rate for everything it
//! counts, the same for every customer: its list price. A meter whose price depends on the
//! customer's plan, volume, or country, or on what a call carries (a model's mode, a language, a
//! time of day), is the organization's to price.
//!
//! The user guide lists every meter and its list price (`docs/user-guide/meters.md`), which a
//! test holds it to.

use crate::InvalidValue;
use crate::ids::{MeterId, Vendor, VendorMeter};
use crate::model::{MeterDefinition, Price};
use crate::num::{Microdollars, Timestamp, Units};

/// One revision of the default meters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    /// The meters, in the order the history records them.
    pub meters: Vec<MeterDefinition>,
}

/// Revision 1's meters: each one's id, its vendor, and the vendor's name for what it counts. By
/// vendor, then as the vendor's pricing page lists them. No prices.
#[rustfmt::skip]
const FIRST_METERS: &[(&str, &str, &str)] = &[
    // Anthropic: per model, base input, cache writes for each lifetime, cache reads, and output,
    // which its `usage` reports apart; and server-side web searches.
    ("anthropic.claude-opus-5-5.input-tokens", "anthropic", "claude-opus-5-5 base input tokens"),
    ("anthropic.claude-opus-5-5.cache-write-5m-tokens", "anthropic", "claude-opus-5-5 5m cache writes"),
    ("anthropic.claude-opus-5-5.cache-write-1h-tokens", "anthropic", "claude-opus-5-5 1h cache writes"),
    ("anthropic.claude-opus-5-5.cache-read-tokens", "anthropic", "claude-opus-5-5 cache hits & refreshes"),
    ("anthropic.claude-opus-5-5.output-tokens", "anthropic", "claude-opus-5-5 output tokens"),
    ("anthropic.claude-sonnet-5-5.input-tokens", "anthropic", "claude-sonnet-5-5 base input tokens"),
    ("anthropic.claude-sonnet-5-5.cache-write-5m-tokens", "anthropic", "claude-sonnet-5-5 5m cache writes"),
    ("anthropic.claude-sonnet-5-5.cache-write-1h-tokens", "anthropic", "claude-sonnet-5-5 1h cache writes"),
    ("anthropic.claude-sonnet-5-5.cache-read-tokens", "anthropic", "claude-sonnet-5-5 cache hits & refreshes"),
    ("anthropic.claude-sonnet-5-5.output-tokens", "anthropic", "claude-sonnet-5-5 output tokens"),
    ("anthropic.claude-haiku-5-5.input-tokens", "anthropic", "claude-haiku-5-5 base input tokens"),
    ("anthropic.claude-haiku-5-5.cache-write-5m-tokens", "anthropic", "claude-haiku-5-5 5m cache writes"),
    ("anthropic.claude-haiku-5-5.cache-write-1h-tokens", "anthropic", "claude-haiku-5-5 1h cache writes"),
    ("anthropic.claude-haiku-5-5.cache-read-tokens", "anthropic", "claude-haiku-5-5 cache hits & refreshes"),
    ("anthropic.claude-haiku-5-5.output-tokens", "anthropic", "claude-haiku-5-5 output tokens"),
    ("anthropic.web-search.requests", "anthropic", "web search"),
    // AssemblyAI: audio transcribed, pre-recorded and streaming.
    ("assemblyai.async-audio-seconds", "assemblyai", "pre-recorded speech-to-text"),
    ("assemblyai.streaming-audio-seconds", "assemblyai", "streaming speech-to-text"),
    // DeepSeek: per model, input that misses the cache, input that hits it, and output.
    ("deepseek.deepseek-v4-pro.input-tokens", "deepseek", "deepseek-v4-pro input tokens (cache miss)"),
    ("deepseek.deepseek-v4-pro.cached-input-tokens", "deepseek", "deepseek-v4-pro input tokens (cache hit)"),
    ("deepseek.deepseek-v4-pro.output-tokens", "deepseek", "deepseek-v4-pro output tokens"),
    ("deepseek.deepseek-flash.input-tokens", "deepseek", "deepseek-flash input tokens (cache miss)"),
    ("deepseek.deepseek-flash.cached-input-tokens", "deepseek", "deepseek-flash input tokens (cache hit)"),
    ("deepseek.deepseek-flash.output-tokens", "deepseek", "deepseek-flash output tokens"),
    // Deepgram: Nova-3 speech-to-text, pre-recorded and streaming, and Aura-2 text-to-speech.
    ("deepgram.nova-3.prerecorded-audio-seconds", "deepgram", "Nova-3 pre-recorded"),
    ("deepgram.nova-3.streaming-audio-seconds", "deepgram", "Nova-3 streaming"),
    ("deepgram.aura-2.characters", "deepgram", "Aura-2 text-to-speech"),
    // ElevenLabs: text-to-speech by model tier, and Scribe speech-to-text.
    ("elevenlabs.multilingual-v2.characters", "elevenlabs", "Multilingual v2 text-to-speech"),
    ("elevenlabs.flash.characters", "elevenlabs", "Flash / Turbo text-to-speech"),
    ("elevenlabs.scribe.audio-seconds", "elevenlabs", "Scribe speech-to-text"),
    // Exa: searches, and pages of contents, each counted once for each kind of content asked
    // for (text, highlights, summary).
    ("exa.search.requests", "exa", "search"),
    ("exa.contents.pages", "exa", "contents, per page and content type"),
    // Firecrawl: credits, which each scrape, crawl, map, and search spends.
    ("firecrawl.credits", "firecrawl", "credits"),
    // Gemini: per model, input, cached input, and output (thinking included); and embeddings.
    ("google-gemini.gemini-4-carbon.input-tokens", "google-gemini", "gemini-4-carbon input"),
    ("google-gemini.gemini-4-carbon.cached-input-tokens", "google-gemini", "gemini-4-carbon context caching"),
    ("google-gemini.gemini-4-carbon.output-tokens", "google-gemini", "gemini-4-carbon output"),
    ("google-gemini.gemini-3.8-flash.input-tokens", "google-gemini", "gemini-3.8-flash input"),
    ("google-gemini.gemini-3.8-flash.cached-input-tokens", "google-gemini", "gemini-3.8-flash context caching"),
    ("google-gemini.gemini-3.8-flash.output-tokens", "google-gemini", "gemini-3.8-flash output"),
    ("google-gemini.gemini-3.5-flash-lite.input-tokens", "google-gemini", "gemini-3.5-flash-lite input"),
    ("google-gemini.gemini-3.5-flash-lite.cached-input-tokens", "google-gemini", "gemini-3.5-flash-lite context caching"),
    ("google-gemini.gemini-3.5-flash-lite.output-tokens", "google-gemini", "gemini-3.5-flash-lite output"),
    ("google-gemini.gemini-embedding-2.input-tokens", "google-gemini", "gemini-embedding-2 input"),
    // Google Maps Platform: requests, by the SKU each is billed as.
    ("google-maps.geocoding.requests", "google-maps", "Geocoding"),
    ("google-maps.autocomplete.requests", "google-maps", "Autocomplete Requests"),
    ("google-maps.place-details-essentials.requests", "google-maps", "Place Details Essentials"),
    ("google-maps.place-details-pro.requests", "google-maps", "Place Details Pro"),
    ("google-maps.text-search-pro.requests", "google-maps", "Text Search Pro"),
    ("google-maps.nearby-search-pro.requests", "google-maps", "Nearby Search Pro"),
    ("google-maps.compute-routes-essentials.requests", "google-maps", "Compute Routes Essentials"),
    // OpenAI: per model, input, cached input, cache writes for each lifetime, and output;
    // embeddings; and web search calls.
    ("openai.gpt-6.2-sol.input-tokens", "openai", "gpt-6.2-sol input"),
    ("openai.gpt-6.2-sol.cached-input-tokens", "openai", "gpt-6.2-sol cached input"),
    ("openai.gpt-6.2-sol.cache-write-30m-tokens", "openai", "gpt-6.2-sol 30m cache writes"),
    ("openai.gpt-6.2-sol.cache-write-12h-tokens", "openai", "gpt-6.2-sol 12h cache writes"),
    ("openai.gpt-6.2-sol.output-tokens", "openai", "gpt-6.2-sol output"),
    ("openai.gpt-6.1-terra.input-tokens", "openai", "gpt-6.1-terra input"),
    ("openai.gpt-6.1-terra.cached-input-tokens", "openai", "gpt-6.1-terra cached input"),
    ("openai.gpt-6.1-terra.cache-write-30m-tokens", "openai", "gpt-6.1-terra 30m cache writes"),
    ("openai.gpt-6.1-terra.cache-write-12h-tokens", "openai", "gpt-6.1-terra 12h cache writes"),
    ("openai.gpt-6.1-terra.output-tokens", "openai", "gpt-6.1-terra output"),
    ("openai.gpt-6-luna.input-tokens", "openai", "gpt-6-luna input"),
    ("openai.gpt-6-luna.cached-input-tokens", "openai", "gpt-6-luna cached input"),
    ("openai.gpt-6-luna.cache-write-30m-tokens", "openai", "gpt-6-luna 30m cache writes"),
    ("openai.gpt-6-luna.cache-write-12h-tokens", "openai", "gpt-6-luna 12h cache writes"),
    ("openai.gpt-6-luna.output-tokens", "openai", "gpt-6-luna output"),
    ("openai.text-embedding-3-small.input-tokens", "openai", "text-embedding-3-small"),
    ("openai.text-embedding-3-large.input-tokens", "openai", "text-embedding-3-large"),
    ("openai.web-search.calls", "openai", "web search tool calls"),
    // OpenRouter: what its models cost, as it charges its credits, in micro-dollars.
    ("openrouter.microdollars", "openrouter", "credits"),
    // Perplexity: per Sonar model, input, output, and requests, whose fee depends on the search
    // context size.
    ("perplexity.sonar.input-tokens", "perplexity", "sonar input tokens"),
    ("perplexity.sonar.output-tokens", "perplexity", "sonar output tokens"),
    ("perplexity.sonar.requests", "perplexity", "sonar requests"),
    ("perplexity.sonar-pro.input-tokens", "perplexity", "sonar-pro input tokens"),
    ("perplexity.sonar-pro.output-tokens", "perplexity", "sonar-pro output tokens"),
    ("perplexity.sonar-pro.requests", "perplexity", "sonar-pro requests"),
    // Pinecone: read and write units.
    ("pinecone.read-units", "pinecone", "read units"),
    ("pinecone.write-units", "pinecone", "write units"),
    // Pipedream: credits, which workflows spend as they run.
    ("pipedream.credits", "pipedream", "credits"),
    // Resend: emails sent.
    ("resend.emails", "resend", "emails"),
    // SendGrid: emails sent.
    ("sendgrid.emails", "sendgrid", "emails"),
    // Tavily: API credits, which each search and extract spends.
    ("tavily.credits", "tavily", "API credits"),
    // Twilio: SMS segments, and voice minutes each way, which are priced apart.
    ("twilio.sms-segments", "twilio", "SMS"),
    ("twilio.voice-outbound-minutes", "twilio", "voice outbound"),
    ("twilio.voice-inbound-minutes", "twilio", "voice inbound"),
    // Voyage AI: embedding tokens, per model.
    ("voyage.voyage-4-large.tokens", "voyage", "voyage-4-large"),
    ("voyage.voyage-4.tokens", "voyage", "voyage-4"),
    ("voyage.voyage-4-lite.tokens", "voyage", "voyage-4-lite"),
    // xAI: per Grok model, input, cached input, and output.
    ("xai.grok-4.7.input-tokens", "xai", "grok-4.7 input"),
    ("xai.grok-4.7.cached-input-tokens", "xai", "grok-4.7 cached input"),
    ("xai.grok-4.7.output-tokens", "xai", "grok-4.7 output"),
    ("xai.grok-4.3.input-tokens", "xai", "grok-4.3 input"),
    ("xai.grok-4.3.cached-input-tokens", "xai", "grok-4.3 cached input"),
    ("xai.grok-4.3.output-tokens", "xai", "grok-4.3 output"),
];

/// Revision 2's meters: GitHub Actions' runners, one for each SKU GitHub bills, in minutes, and
/// each one's list price per minute in micro-dollars. GitHub bills each job's minutes, rounded up to a
/// whole minute, at its runner's SKU. As its pricing page lists them
/// (<https://docs.github.com/en/billing/reference/actions-runner-pricing>): standard runners,
/// then larger runners, x64, arm64, and GPU. A meter's id is `github.`, the SKU with `-` for `_`,
/// then `.minutes`; its vendor meter is the SKU.
#[rustfmt::skip]
const GITHUB_ACTIONS: &[(&str, u64)] = &[
    ("actions_linux_slim", 2_000),
    ("actions_linux", 6_000),
    ("actions_linux_arm", 5_000),
    ("actions_windows", 10_000),
    ("actions_windows_arm", 10_000),
    ("actions_macos", 62_000),
    ("linux_2_core_advanced", 6_000),
    ("linux_4_core", 12_000),
    ("linux_8_core", 22_000),
    ("linux_16_core", 42_000),
    ("linux_32_core", 82_000),
    ("linux_64_core", 162_000),
    ("linux_96_core", 252_000),
    ("windows_4_core", 22_000),
    ("windows_8_core", 42_000),
    ("windows_16_core", 82_000),
    ("windows_32_core", 162_000),
    ("windows_64_core", 322_000),
    ("windows_96_core", 552_000),
    ("macos_l", 77_000),
    ("linux_2_core_arm", 5_000),
    ("linux_4_core_arm", 8_000),
    ("linux_8_core_arm", 14_000),
    ("linux_16_core_arm", 26_000),
    ("linux_32_core_arm", 50_000),
    ("linux_64_core_arm", 98_000),
    ("windows_2_core_arm", 8_000),
    ("windows_4_core_arm", 14_000),
    ("windows_8_core_arm", 26_000),
    ("windows_16_core_arm", 50_000),
    ("windows_32_core_arm", 98_000),
    ("windows_64_core_arm", 194_000),
    ("macos_xl", 102_000),
    ("linux_4_core_gpu", 52_000),
    ("windows_4_core_gpu", 102_000),
];

/// When GitHub's runner prices took effect: 2026-01-01T00:00:00Z, the day it cut them.
const GITHUB_ACTIONS_PRICED_FROM: i64 = 1_767_225_600_000;

/// When revision 1's meters' list prices start: 2026-12-01T00:00:00Z, the month the default meters
/// were first used in, so they price nearly every reservation on them. Each is its vendor's list
/// price throughout, as its pricing page said on 2026-12-07.
const LISTED_FROM: i64 = 1_796_083_200_000;

/// When Gemini 3.8 Flash's prices double: 2027-01-01T00:00:00Z, as its pricing page announces.
const GEMINI_FLASH_RAISED_FROM: i64 = 1_798_761_600_000;

/// A price per million units, and per thousand, as vendors quote them.
const MILLION: u64 = 1_000_000;
const THOUSAND: u64 = 1_000;

/// List prices for revision 1's meters, each its meter, when it starts, and micro-dollars for a
/// number of units, as the vendor quotes it. By vendor, as revision 1 lists them. No two of a
/// meter's start together; a vendor's new price is a row of its own. Model providers' are the standard rate for a prompt of ordinary length: batch, priority,
/// regional processing, and long prompts bill otherwise, which the guide's Meters page says, vendor
/// by vendor. Meters not here have no default price, and the guide says why.
#[rustfmt::skip]
const PRICES: &[(&str, i64, u64, u64)] = &[
    // Anthropic (<https://platform.claude.com/docs/en/about-claude/pricing>). Haiku 5.5's are for
    // prompts up to 100,000 tokens; longer ones pay five times as much.
    ("anthropic.claude-opus-5-5.input-tokens", LISTED_FROM, 4_000_000, MILLION),
    ("anthropic.claude-opus-5-5.cache-write-5m-tokens", LISTED_FROM, 5_000_000, MILLION),
    ("anthropic.claude-opus-5-5.cache-write-1h-tokens", LISTED_FROM, 8_000_000, MILLION),
    ("anthropic.claude-opus-5-5.cache-read-tokens", LISTED_FROM, 200_000, MILLION),
    ("anthropic.claude-opus-5-5.output-tokens", LISTED_FROM, 20_000_000, MILLION),
    ("anthropic.claude-sonnet-5-5.input-tokens", LISTED_FROM, 2_000_000, MILLION),
    ("anthropic.claude-sonnet-5-5.cache-write-5m-tokens", LISTED_FROM, 2_500_000, MILLION),
    ("anthropic.claude-sonnet-5-5.cache-write-1h-tokens", LISTED_FROM, 4_000_000, MILLION),
    ("anthropic.claude-sonnet-5-5.cache-read-tokens", LISTED_FROM, 100_000, MILLION),
    ("anthropic.claude-sonnet-5-5.output-tokens", LISTED_FROM, 10_000_000, MILLION),
    ("anthropic.claude-haiku-5-5.input-tokens", LISTED_FROM, 100_000, MILLION),
    ("anthropic.claude-haiku-5-5.cache-write-5m-tokens", LISTED_FROM, 125_000, MILLION),
    ("anthropic.claude-haiku-5-5.cache-write-1h-tokens", LISTED_FROM, 200_000, MILLION),
    ("anthropic.claude-haiku-5-5.cache-read-tokens", LISTED_FROM, 10_000, MILLION),
    ("anthropic.claude-haiku-5-5.output-tokens", LISTED_FROM, 500_000, MILLION),
    ("anthropic.web-search.requests", LISTED_FROM, 10_000_000, THOUSAND),
    // Deepgram (<https://deepgram.com/pricing>): Aura-2 at the pay-as-you-go rate.
    ("deepgram.aura-2.characters", LISTED_FROM, 30_000, THOUSAND),
    // ElevenLabs (<https://elevenlabs.io/pricing/api>): the same dollar price on every plan.
    ("elevenlabs.multilingual-v2.characters", LISTED_FROM, 80_000, THOUSAND),
    ("elevenlabs.flash.characters", LISTED_FROM, 40_000, THOUSAND),
    // Exa (<https://exa.ai/pricing>): contents, per page and content type.
    ("exa.contents.pages", LISTED_FROM, 1_000_000, THOUSAND),
    // Gemini (<https://aistudio.google.com/docs/pricing>), the paid tier's standard rate.
    ("google-gemini.gemini-4-carbon.input-tokens", LISTED_FROM, 4_000_000, MILLION),
    ("google-gemini.gemini-4-carbon.cached-input-tokens", LISTED_FROM, 200_000, MILLION),
    ("google-gemini.gemini-4-carbon.output-tokens", LISTED_FROM, 20_000_000, MILLION),
    ("google-gemini.gemini-3.8-flash.input-tokens", LISTED_FROM, 750_000, MILLION),
    ("google-gemini.gemini-3.8-flash.input-tokens", GEMINI_FLASH_RAISED_FROM, 1_500_000, MILLION),
    ("google-gemini.gemini-3.8-flash.cached-input-tokens", LISTED_FROM, 75_000, MILLION),
    ("google-gemini.gemini-3.8-flash.cached-input-tokens", GEMINI_FLASH_RAISED_FROM, 150_000, MILLION),
    ("google-gemini.gemini-3.8-flash.output-tokens", LISTED_FROM, 3_750_000, MILLION),
    ("google-gemini.gemini-3.8-flash.output-tokens", GEMINI_FLASH_RAISED_FROM, 7_500_000, MILLION),
    ("google-gemini.gemini-3.5-flash-lite.input-tokens", LISTED_FROM, 300_000, MILLION),
    ("google-gemini.gemini-3.5-flash-lite.cached-input-tokens", LISTED_FROM, 30_000, MILLION),
    ("google-gemini.gemini-3.5-flash-lite.output-tokens", LISTED_FROM, 2_500_000, MILLION),
    // OpenAI (<https://developers.openai.com/api/docs/pricing>), for prompts up to 272,000 tokens;
    // longer ones pay twice as much for input and cache, and half again for output.
    ("openai.gpt-6.2-sol.input-tokens", LISTED_FROM, 2_000_000, MILLION),
    ("openai.gpt-6.2-sol.cached-input-tokens", LISTED_FROM, 100_000, MILLION),
    ("openai.gpt-6.2-sol.cache-write-30m-tokens", LISTED_FROM, 2_500_000, MILLION),
    ("openai.gpt-6.2-sol.cache-write-12h-tokens", LISTED_FROM, 5_000_000, MILLION),
    ("openai.gpt-6.2-sol.output-tokens", LISTED_FROM, 10_000_000, MILLION),
    ("openai.gpt-6.1-terra.input-tokens", LISTED_FROM, 1_000_000, MILLION),
    ("openai.gpt-6.1-terra.cached-input-tokens", LISTED_FROM, 50_000, MILLION),
    ("openai.gpt-6.1-terra.cache-write-30m-tokens", LISTED_FROM, 1_250_000, MILLION),
    ("openai.gpt-6.1-terra.cache-write-12h-tokens", LISTED_FROM, 2_500_000, MILLION),
    ("openai.gpt-6.1-terra.output-tokens", LISTED_FROM, 5_000_000, MILLION),
    ("openai.gpt-6-luna.input-tokens", LISTED_FROM, 100_000, MILLION),
    ("openai.gpt-6-luna.cached-input-tokens", LISTED_FROM, 10_000, MILLION),
    ("openai.gpt-6-luna.cache-write-30m-tokens", LISTED_FROM, 125_000, MILLION),
    ("openai.gpt-6-luna.cache-write-12h-tokens", LISTED_FROM, 250_000, MILLION),
    ("openai.gpt-6-luna.output-tokens", LISTED_FROM, 500_000, MILLION),
    ("openai.text-embedding-3-small.input-tokens", LISTED_FROM, 20_000, MILLION),
    ("openai.text-embedding-3-large.input-tokens", LISTED_FROM, 130_000, MILLION),
    ("openai.web-search.calls", LISTED_FROM, 10_000_000, THOUSAND),
    // OpenRouter: its credits are dollars, charged at face value as they are spent; its fee is
    // charged when they are bought.
    ("openrouter.microdollars", LISTED_FROM, 1, 1),
    // Tavily (<https://docs.tavily.com/documentation/api-credits>): the pay-as-you-go rate.
    ("tavily.credits", LISTED_FROM, 8_000, 1),
    // Voyage AI (<https://docs.voyageai.com/docs/pricing>).
    ("voyage.voyage-4-large.tokens", LISTED_FROM, 120_000, MILLION),
    ("voyage.voyage-4.tokens", LISTED_FROM, 60_000, MILLION),
    ("voyage.voyage-4-lite.tokens", LISTED_FROM, 20_000, MILLION),
    // xAI (<https://docs.grok.com/developers/pricing>), for prompts under 200,000 tokens; longer ones pay
    // twice as much.
    ("xai.grok-4.7.input-tokens", LISTED_FROM, 2_000_000, MILLION),
    ("xai.grok-4.7.cached-input-tokens", LISTED_FROM, 500_000, MILLION),
    ("xai.grok-4.7.output-tokens", LISTED_FROM, 6_000_000, MILLION),
    ("xai.grok-4.3.input-tokens", LISTED_FROM, 1_250_000, MILLION),
    ("xai.grok-4.3.cached-input-tokens", LISTED_FROM, 200_000, MILLION),
    ("xai.grok-4.3.output-tokens", LISTED_FROM, 2_500_000, MILLION),
];

/// Every revision, in order, each checked by the value rules any meter keeps. Every one keeps
/// them, which a test holds the list to; an error names the first that doesn't.
pub fn revisions() -> Result<Vec<Revision>, InvalidValue> {
    Ok(vec![
        Revision {
            meters: FIRST_METERS
                .iter()
                .map(|&(id, vendor, vendor_meter)| meter(id, vendor, vendor_meter))
                .collect::<Result<_, _>>()?,
        },
        Revision {
            meters: GITHUB_ACTIONS
                .iter()
                .map(|&(sku, _)| github_meter(sku))
                .collect::<Result<_, _>>()?,
        },
        // Revision 3 copied list prices into every organization, before they were the
        // deployment's (`default_prices`); it is kept, with no meters, so organizations given it
        // count it, and the next revision is the fourth for all of them.
        Revision { meters: Vec::new() },
    ])
}

/// Every revision's meters, in order: what a new organization has.
pub fn default_meters() -> Result<Vec<MeterDefinition>, InvalidValue> {
    Ok(revisions()?
        .into_iter()
        .flat_map(|revision| revision.meters)
        .collect())
}

/// The default meters' list prices: GitHub's runners from the day GitHub's prices took effect,
/// then [`PRICES`], each checked by the value rules any price keeps.
pub fn default_prices() -> Result<Vec<Price>, InvalidValue> {
    let github = Timestamp::try_from(GITHUB_ACTIONS_PRICED_FROM)?;
    let runners = GITHUB_ACTIONS.iter().map(|&(sku, per_minute)| {
        Ok(Price {
            meter: github_meter(sku)?.id,
            starts_at: github,
            microdollars: Microdollars::new(per_minute)?,
            units: Units::new(1)?,
            tiers: None,
        })
    });
    let listed = PRICES
        .iter()
        .map(|&(meter, starts_at, microdollars, units)| {
            Ok(Price {
                meter: MeterId::parse(meter)?,
                starts_at: Timestamp::try_from(starts_at)?,
                microdollars: Microdollars::new(microdollars)?,
                units: Units::new(units)?,
                tiers: None,
            })
        });
    runners.chain(listed).collect()
}

/// A GitHub Actions runner's meter: `github.`, its SKU with `-` for `_`, then `.minutes`.
fn github_meter(sku: &str) -> Result<MeterDefinition, InvalidValue> {
    meter(
        &format!("github.{}.minutes", sku.replace('_', "-")),
        "github",
        sku,
    )
}

/// A meter from its parts, each checked by its value rule.
fn meter(id: &str, vendor: &str, vendor_meter: &str) -> Result<MeterDefinition, InvalidValue> {
    Ok(MeterDefinition {
        id: MeterId::parse(id)?,
        vendor: Vendor::parse(vendor)?,
        vendor_meter: VendorMeter::parse(vendor_meter)?,
    })
}
