---
title: "Meters"
summary: "Meters define what a vendor charges for, measured in whole units like tokens, credits, or calls."
order: 4
---

# Meters

A meter represents something a vendor bills you for, counted in whole units such as model tokens,
Pipedream credits, or API calls. Every reservation charges one or more meters, and budgets cap
spend on either a single meter or multiple meters combined in dollars.

Each meter has:

- **Id**: the identifier your services pass when making a reservation, such as `openai-tokens`.
  IDs can contain letters, digits, `.`, `_`, `:`, and `-`.
- **Vendor**: the provider charging for it, such as `openai`. The Budgets page groups budgets by
  vendor.
- **Vendor's name**: how the vendor labels this usage item, such as `tokens`, so spend can be
  matched against vendor usage reports.

## Choosing the unit

Count in whatever whole-number unit the vendor bills in:

- **Token-based APIs:** count tokens.
- **Currency-billed APIs:** count **micro-dollars** (millionths of a dollar). This gives enough
  precision for fractional per-call pricing (for example, $0.00001 per verification is 10
  micro-dollars).
- **Rate limits:** count **calls**. Reserve `1` per call and set a unit-based budget on the meter
  to cap requests per window.

If a vendor prices input and output tokens differently, define a separate meter for each. A single
reservation can charge multiple meters at once. Similarly, when different models have different
rates, define separate meters per model and token type, then cap them together with a
[dollar budget](budgets.md).

## Changing a meter

A meter's ID, vendor, and vendor's name can't be edited after it's created. Because Tidegate
doesn't enforce unit semantics, it's up to your services to keep reporting the same unit on a
given meter, because mixing units will corrupt your totals. If a vendor changes its billing unit,
define a new meter. You can update a meter's [price](prices.md#prices-over-time) at any time.

An admin can delete a meter (along with its budgets and prices) as long as no reservation has
charged it yet, freeing its ID to be reused. Once a meter has recorded spend, it can't be deleted
so historical spend is never orphaned.

## The meters every organization has

Every organization comes preloaded with meters for 21 widely used usage-priced APIs, so your
services can start reserving right away. On the History page, these appear as defined by Tidegate
either when your organization was created or when Tidegate later introduced a new vendor. When
Tidegate adds new default meters, existing organizations receive them automatically. Any meter you
already defined with the same ID is left untouched, and any default meter you deleted won't be
re-added. Once created, these meters belong to your organization just like custom ones: an admin
can remove unused ones (as long as no reservation has charged them) and add custom meters
alongside them.

Default meters start with no budgets. Whenever a vendor publishes a single public pay-as-you-go
rate that applies to everyone, Tidegate applies that list price automatically (effective December 1,
2026, or January 1, 2026 for GitHub Actions runners), shown in the tables below. Tidegate keeps list
prices current as vendors update rates. Because list prices reflect standard public pricing without
custom contracts, add your own price starting from its effective date if you have negotiated rates
or plan discounts (such as Deepgram's Growth plan or Tavily's monthly plans; see
[Prices](prices.md)). Your prices override list prices from that date forward.

Meters listed as `none` have no single universal rate: pricing depends on your plan or volume
(Firecrawl, Pinecone, Pipedream, Resend, SendGrid, and Google Maps free allowances/tiers),
destination country and carrier (Twilio), time of day (DeepSeek), or options the meter doesn't
separate (AssemblyAI models, Deepgram Nova-3 language/streaming promotions, ElevenLabs Scribe
batch vs. realtime, Exa search types, Gemini Embedding 2 content types, and Perplexity search
context size). Set those prices from your contract or the vendor's pricing page before creating
dollar budgets on them.

For model providers, list prices reflect standard-length prompts. Certain workloads are billed
differently:

- **Long prompts:** Claude Haiku 5.5 charges 5× on prompts over 100,000 tokens; OpenAI charges 2×
  for input/caching and 1.5× for output over 272,000 tokens; and xAI charges 2× at 200,000 tokens
  or more. These multipliers apply to every token in the request. Default list prices don't include
  long-prompt tiers yet; to model them, add
  [higher rates for large requests](prices.md#higher-rates-for-large-requests) to the model's
  prices.
- **Processing tiers:** Batch requests cost roughly half as much, while priority/fast processing
  and regional or data-residency endpoints cost more.

If your services send significant traffic at those rates, define separate meters priced
accordingly. Free allowances (such as Voyage AI's first 200 million tokens or included plan
credits) are not deducted, so spend at list prices will exceed your vendor invoice until those
allowances are exhausted.

Each default meter ID follows the pattern `<vendor>.<what-it-counts>.<unit>`, using units like
tokens, characters, seconds of audio, minutes, requests, calls, pages, emails, SMS segments, read
or write units, or vendor credits. Model providers have one meter per model and token type since
each is billed at a different rate. A few vendor-specific details to keep in mind:

- **OpenAI:** OpenAI's `input_tokens` field includes cached reads and cache writes. Reserve cache
  reads on `cached-input-tokens`, cache writes on `cache-write-30m-tokens` or
  `cache-write-12h-tokens`, and only the remaining uncached tokens on `input-tokens`.
- **Anthropic:** Anthropic's `input_tokens` already excludes cache reads and writes, so you can
  report each field directly to its corresponding meter.
- **OpenRouter:** OpenRouter bills every model in dollars, so its meter counts micro-dollars (set
  to $1 per million, i.e., 1 micro-dollar per unit; OpenRouter charges its platform fee when you
  purchase credits rather than when you spend them).
- **Perplexity:** Perplexity's per-request fee depends on the search context size you request, so
  price its `requests` meters according to the size you use.
- **Exa:** Exa bills content retrieval per page and content type, so fetching a page with both text
  and highlights counts as `2` on `exa.contents.pages`.

The default model meters reflect each vendor's current lineup as of December 2026. For models
released later, define a custom meter just like any other.

### Anthropic (`anthropic`)

| Meter                                               | What the vendor calls it                 | List price         |
| --------------------------------------------------- | ---------------------------------------- | ------------------ |
| `anthropic.claude-opus-5-5.input-tokens`            | claude-opus-5-5 base input tokens        | $4 per million     |
| `anthropic.claude-opus-5-5.cache-write-5m-tokens`   | claude-opus-5-5 5m cache writes          | $5 per million     |
| `anthropic.claude-opus-5-5.cache-write-1h-tokens`   | claude-opus-5-5 1h cache writes          | $8 per million     |
| `anthropic.claude-opus-5-5.cache-read-tokens`       | claude-opus-5-5 cache hits & refreshes   | $0.20 per million  |
| `anthropic.claude-opus-5-5.output-tokens`           | claude-opus-5-5 output tokens            | $20 per million    |
| `anthropic.claude-sonnet-5-5.input-tokens`          | claude-sonnet-5-5 base input tokens      | $2 per million     |
| `anthropic.claude-sonnet-5-5.cache-write-5m-tokens` | claude-sonnet-5-5 5m cache writes        | $2.50 per million  |
| `anthropic.claude-sonnet-5-5.cache-write-1h-tokens` | claude-sonnet-5-5 1h cache writes        | $4 per million     |
| `anthropic.claude-sonnet-5-5.cache-read-tokens`     | claude-sonnet-5-5 cache hits & refreshes | $0.10 per million  |
| `anthropic.claude-sonnet-5-5.output-tokens`         | claude-sonnet-5-5 output tokens          | $10 per million    |
| `anthropic.claude-haiku-5-5.input-tokens`           | claude-haiku-5-5 base input tokens       | $0.10 per million  |
| `anthropic.claude-haiku-5-5.cache-write-5m-tokens`  | claude-haiku-5-5 5m cache writes         | $0.125 per million |
| `anthropic.claude-haiku-5-5.cache-write-1h-tokens`  | claude-haiku-5-5 1h cache writes         | $0.20 per million  |
| `anthropic.claude-haiku-5-5.cache-read-tokens`      | claude-haiku-5-5 cache hits & refreshes  | $0.01 per million  |
| `anthropic.claude-haiku-5-5.output-tokens`          | claude-haiku-5-5 output tokens           | $0.50 per million  |
| `anthropic.web-search.requests`                     | web search                               | $10 per 1,000      |

### AssemblyAI (`assemblyai`)

| Meter                                | What the vendor calls it    | List price |
| ------------------------------------ | --------------------------- | ---------- |
| `assemblyai.async-audio-seconds`     | pre-recorded speech-to-text | none       |
| `assemblyai.streaming-audio-seconds` | streaming speech-to-text    | none       |

### DeepSeek (`deepseek`)

| Meter                                          | What the vendor calls it                  | List price |
| ---------------------------------------------- | ----------------------------------------- | ---------- |
| `deepseek.deepseek-v4-pro.input-tokens`        | deepseek-v4-pro input tokens (cache miss) | none       |
| `deepseek.deepseek-v4-pro.cached-input-tokens` | deepseek-v4-pro input tokens (cache hit)  | none       |
| `deepseek.deepseek-v4-pro.output-tokens`       | deepseek-v4-pro output tokens             | none       |
| `deepseek.deepseek-flash.input-tokens`         | deepseek-flash input tokens (cache miss)  | none       |
| `deepseek.deepseek-flash.cached-input-tokens`  | deepseek-flash input tokens (cache hit)   | none       |
| `deepseek.deepseek-flash.output-tokens`        | deepseek-flash output tokens              | none       |

### Deepgram (`deepgram`)

| Meter                                       | What the vendor calls it | List price      |
| ------------------------------------------- | ------------------------ | --------------- |
| `deepgram.nova-3.prerecorded-audio-seconds` | Nova-3 pre-recorded      | none            |
| `deepgram.nova-3.streaming-audio-seconds`   | Nova-3 streaming         | none            |
| `deepgram.aura-2.characters`                | Aura-2 text-to-speech    | $0.03 per 1,000 |

### ElevenLabs (`elevenlabs`)

| Meter                                   | What the vendor calls it       | List price      |
| --------------------------------------- | ------------------------------ | --------------- |
| `elevenlabs.multilingual-v2.characters` | Multilingual v2 text-to-speech | $0.08 per 1,000 |
| `elevenlabs.flash.characters`           | Flash / Turbo text-to-speech   | $0.04 per 1,000 |
| `elevenlabs.scribe.audio-seconds`       | Scribe speech-to-text          | none            |

### Exa (`exa`)

| Meter                 | What the vendor calls it            | List price   |
| --------------------- | ----------------------------------- | ------------ |
| `exa.search.requests` | search                              | none         |
| `exa.contents.pages`  | contents, per page and content type | $1 per 1,000 |

### Firecrawl (`firecrawl`)

| Meter               | What the vendor calls it | List price |
| ------------------- | ------------------------ | ---------- |
| `firecrawl.credits` | credits                  | none       |

### GitHub Actions (`github`)

GitHub Actions has one meter per billable runner, counted in whole minutes (rounded up per job,
matching GitHub's billing). Each meter comes pre-priced at GitHub's list price effective
January 1, 2026, and its vendor name matches the SKU on GitHub's bills and usage reports. Because
GitHub doesn't bill standard runners on public repositories, and most plans include free monthly
minutes, Tidegate's reported spend will exceed your GitHub bill until you exhaust your included
allowance. See [GitHub Actions](github-actions.md) to set up Tidegate's GitHub App or workflow
action.

| Meter                                  | What the vendor calls it | Price per minute |
| -------------------------------------- | ------------------------ | ---------------- |
| `github.actions-linux-slim.minutes`    | `actions_linux_slim`     | $0.002           |
| `github.actions-linux.minutes`         | `actions_linux`          | $0.006           |
| `github.actions-linux-arm.minutes`     | `actions_linux_arm`      | $0.005           |
| `github.actions-windows.minutes`       | `actions_windows`        | $0.010           |
| `github.actions-windows-arm.minutes`   | `actions_windows_arm`    | $0.010           |
| `github.actions-macos.minutes`         | `actions_macos`          | $0.062           |
| `github.linux-2-core-advanced.minutes` | `linux_2_core_advanced`  | $0.006           |
| `github.linux-4-core.minutes`          | `linux_4_core`           | $0.012           |
| `github.linux-8-core.minutes`          | `linux_8_core`           | $0.022           |
| `github.linux-16-core.minutes`         | `linux_16_core`          | $0.042           |
| `github.linux-32-core.minutes`         | `linux_32_core`          | $0.082           |
| `github.linux-64-core.minutes`         | `linux_64_core`          | $0.162           |
| `github.linux-96-core.minutes`         | `linux_96_core`          | $0.252           |
| `github.windows-4-core.minutes`        | `windows_4_core`         | $0.022           |
| `github.windows-8-core.minutes`        | `windows_8_core`         | $0.042           |
| `github.windows-16-core.minutes`       | `windows_16_core`        | $0.082           |
| `github.windows-32-core.minutes`       | `windows_32_core`        | $0.162           |
| `github.windows-64-core.minutes`       | `windows_64_core`        | $0.322           |
| `github.windows-96-core.minutes`       | `windows_96_core`        | $0.552           |
| `github.macos-l.minutes`               | `macos_l`                | $0.077           |
| `github.linux-2-core-arm.minutes`      | `linux_2_core_arm`       | $0.005           |
| `github.linux-4-core-arm.minutes`      | `linux_4_core_arm`       | $0.008           |
| `github.linux-8-core-arm.minutes`      | `linux_8_core_arm`       | $0.014           |
| `github.linux-16-core-arm.minutes`     | `linux_16_core_arm`      | $0.026           |
| `github.linux-32-core-arm.minutes`     | `linux_32_core_arm`      | $0.050           |
| `github.linux-64-core-arm.minutes`     | `linux_64_core_arm`      | $0.098           |
| `github.windows-2-core-arm.minutes`    | `windows_2_core_arm`     | $0.008           |
| `github.windows-4-core-arm.minutes`    | `windows_4_core_arm`     | $0.014           |
| `github.windows-8-core-arm.minutes`    | `windows_8_core_arm`     | $0.026           |
| `github.windows-16-core-arm.minutes`   | `windows_16_core_arm`    | $0.050           |
| `github.windows-32-core-arm.minutes`   | `windows_32_core_arm`    | $0.098           |
| `github.windows-64-core-arm.minutes`   | `windows_64_core_arm`    | $0.194           |
| `github.macos-xl.minutes`              | `macos_xl`               | $0.102           |
| `github.linux-4-core-gpu.minutes`      | `linux_4_core_gpu`       | $0.052           |
| `github.windows-4-core-gpu.minutes`    | `windows_4_core_gpu`     | $0.102           |

### Google Gemini (`google-gemini`)

| Meter                                                     | What the vendor calls it              | List price                                                 |
| --------------------------------------------------------- | ------------------------------------- | ---------------------------------------------------------- |
| `google-gemini.gemini-4-carbon.input-tokens`              | gemini-4-carbon input                 | $4 per million                                             |
| `google-gemini.gemini-4-carbon.cached-input-tokens`       | gemini-4-carbon context caching       | $0.20 per million                                          |
| `google-gemini.gemini-4-carbon.output-tokens`             | gemini-4-carbon output                | $20 per million                                            |
| `google-gemini.gemini-3.8-flash.input-tokens`             | gemini-3.8-flash input                | $0.75 per million; $1.50 per million from January 1, 2027  |
| `google-gemini.gemini-3.8-flash.cached-input-tokens`      | gemini-3.8-flash context caching      | $0.075 per million; $0.15 per million from January 1, 2027 |
| `google-gemini.gemini-3.8-flash.output-tokens`            | gemini-3.8-flash output               | $3.75 per million; $7.50 per million from January 1, 2027  |
| `google-gemini.gemini-3.5-flash-lite.input-tokens`        | gemini-3.5-flash-lite input           | $0.30 per million                                          |
| `google-gemini.gemini-3.5-flash-lite.cached-input-tokens` | gemini-3.5-flash-lite context caching | $0.03 per million                                          |
| `google-gemini.gemini-3.5-flash-lite.output-tokens`       | gemini-3.5-flash-lite output          | $2.50 per million                                          |
| `google-gemini.gemini-embedding-2.input-tokens`           | gemini-embedding-2 input              | none                                                       |

### Google Maps Platform (`google-maps`)

| Meter                                            | What the vendor calls it  | List price |
| ------------------------------------------------ | ------------------------- | ---------- |
| `google-maps.geocoding.requests`                 | Geocoding                 | none       |
| `google-maps.autocomplete.requests`              | Autocomplete Requests     | none       |
| `google-maps.place-details-essentials.requests`  | Place Details Essentials  | none       |
| `google-maps.place-details-pro.requests`         | Place Details Pro         | none       |
| `google-maps.text-search-pro.requests`           | Text Search Pro           | none       |
| `google-maps.nearby-search-pro.requests`         | Nearby Search Pro         | none       |
| `google-maps.compute-routes-essentials.requests` | Compute Routes Essentials | none       |

### OpenAI (`openai`)

| Meter                                         | What the vendor calls it       | List price         |
| --------------------------------------------- | ------------------------------ | ------------------ |
| `openai.gpt-6.2-sol.input-tokens`             | gpt-6.2-sol input              | $2 per million     |
| `openai.gpt-6.2-sol.cached-input-tokens`      | gpt-6.2-sol cached input       | $0.10 per million  |
| `openai.gpt-6.2-sol.cache-write-30m-tokens`   | gpt-6.2-sol 30m cache writes   | $2.50 per million  |
| `openai.gpt-6.2-sol.cache-write-12h-tokens`   | gpt-6.2-sol 12h cache writes   | $5 per million     |
| `openai.gpt-6.2-sol.output-tokens`            | gpt-6.2-sol output             | $10 per million    |
| `openai.gpt-6.1-terra.input-tokens`           | gpt-6.1-terra input            | $1 per million     |
| `openai.gpt-6.1-terra.cached-input-tokens`    | gpt-6.1-terra cached input     | $0.05 per million  |
| `openai.gpt-6.1-terra.cache-write-30m-tokens` | gpt-6.1-terra 30m cache writes | $1.25 per million  |
| `openai.gpt-6.1-terra.cache-write-12h-tokens` | gpt-6.1-terra 12h cache writes | $2.50 per million  |
| `openai.gpt-6.1-terra.output-tokens`          | gpt-6.1-terra output           | $5 per million     |
| `openai.gpt-6-luna.input-tokens`              | gpt-6-luna input               | $0.10 per million  |
| `openai.gpt-6-luna.cached-input-tokens`       | gpt-6-luna cached input        | $0.01 per million  |
| `openai.gpt-6-luna.cache-write-30m-tokens`    | gpt-6-luna 30m cache writes    | $0.125 per million |
| `openai.gpt-6-luna.cache-write-12h-tokens`    | gpt-6-luna 12h cache writes    | $0.25 per million  |
| `openai.gpt-6-luna.output-tokens`             | gpt-6-luna output              | $0.50 per million  |
| `openai.text-embedding-3-small.input-tokens`  | text-embedding-3-small         | $0.02 per million  |
| `openai.text-embedding-3-large.input-tokens`  | text-embedding-3-large         | $0.13 per million  |
| `openai.web-search.calls`                     | web search tool calls          | $10 per 1,000      |

### OpenRouter (`openrouter`)

| Meter                     | What the vendor calls it | List price     |
| ------------------------- | ------------------------ | -------------- |
| `openrouter.microdollars` | credits                  | $1 per million |

### Perplexity (`perplexity`)

| Meter                                | What the vendor calls it | List price |
| ------------------------------------ | ------------------------ | ---------- |
| `perplexity.sonar.input-tokens`      | sonar input tokens       | none       |
| `perplexity.sonar.output-tokens`     | sonar output tokens      | none       |
| `perplexity.sonar.requests`          | sonar requests           | none       |
| `perplexity.sonar-pro.input-tokens`  | sonar-pro input tokens   | none       |
| `perplexity.sonar-pro.output-tokens` | sonar-pro output tokens  | none       |
| `perplexity.sonar-pro.requests`      | sonar-pro requests       | none       |

### Pinecone (`pinecone`)

| Meter                  | What the vendor calls it | List price |
| ---------------------- | ------------------------ | ---------- |
| `pinecone.read-units`  | read units               | none       |
| `pinecone.write-units` | write units              | none       |

### Pipedream (`pipedream`)

| Meter               | What the vendor calls it | List price |
| ------------------- | ------------------------ | ---------- |
| `pipedream.credits` | credits                  | none       |

### Resend (`resend`)

| Meter           | What the vendor calls it | List price |
| --------------- | ------------------------ | ---------- |
| `resend.emails` | emails                   | none       |

### SendGrid (`sendgrid`)

| Meter             | What the vendor calls it | List price |
| ----------------- | ------------------------ | ---------- |
| `sendgrid.emails` | emails                   | none       |

### Tavily (`tavily`)

| Meter            | What the vendor calls it | List price  |
| ---------------- | ------------------------ | ----------- |
| `tavily.credits` | API credits              | $0.008 each |

### Twilio (`twilio`)

| Meter                           | What the vendor calls it | List price |
| ------------------------------- | ------------------------ | ---------- |
| `twilio.sms-segments`           | SMS                      | none       |
| `twilio.voice-outbound-minutes` | voice outbound           | none       |
| `twilio.voice-inbound-minutes`  | voice inbound            | none       |

### Voyage AI (`voyage`)

| Meter                          | What the vendor calls it | List price        |
| ------------------------------ | ------------------------ | ----------------- |
| `voyage.voyage-4-large.tokens` | voyage-4-large           | $0.12 per million |
| `voyage.voyage-4.tokens`       | voyage-4                 | $0.06 per million |
| `voyage.voyage-4-lite.tokens`  | voyage-4-lite            | $0.02 per million |

### xAI (`xai`)

| Meter                              | What the vendor calls it | List price        |
| ---------------------------------- | ------------------------ | ----------------- |
| `xai.grok-4.7.input-tokens`        | grok-4.7 input           | $2 per million    |
| `xai.grok-4.7.cached-input-tokens` | grok-4.7 cached input    | $0.50 per million |
| `xai.grok-4.7.output-tokens`       | grok-4.7 output          | $6 per million    |
| `xai.grok-4.3.input-tokens`        | grok-4.3 input           | $1.25 per million |
| `xai.grok-4.3.cached-input-tokens` | grok-4.3 cached input    | $0.20 per million |
| `xai.grok-4.3.output-tokens`       | grok-4.3 output          | $2.50 per million |
