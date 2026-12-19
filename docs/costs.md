# Costs and cache tiers

Each completed model turn is logged with its cost at the prices in effect when
it ran, and `fusor stats` and `fusor -p --output-format json` add those costs
up. A request that failed after the API started billing it logs its usage but
no cost, so those attempts are priced from the current price table when the
stats are read. If a price changed in between, their cost reflects the new
price. A delegated run's cost, turn count (`num_turns`) and token usage include
its sidekick sessions as well as the lead's.

## Background compaction

By default, the lead can send one extra request to summarise earlier messages
while it works or waits for you. It uses the same model and access as the
lead. The provider may read the earlier messages from cache. Using the summary
changes the start of the next request, which can mean a new cache write.
Concurrent requests can also hit a rate limit.

You can be charged for a summary even if you switch models or quit before
using it. On a ChatGPT plan the request uses allowance and may spend credits.
Fusor reports plan tokens separately and cannot price them. Resuming a session
keeps recorded charges and summaries already in use. A summary still in
progress or waiting to be used is discarded.

With a dollar limit, the lead waits until the threshold to start automatic
compaction, even on a plan. To do the same in an uncapped session, set
[`autoCompactBackgroundEnabled` to `false`](setup.md#automatic-compaction).

`fusor stats` includes metered summary charges in the total and shows their
share as `compaction_usd` in JSON. `compactions` counts installations.
For linked attempts, `compactions_failed` counts failures and rejections.
Cancelled, discarded and unfinished attempts add to neither count.

Only logs with completed background compactions have a wait breakdown.
In `fusor stats --json`, `compaction_waits.completed` counts background jobs
that installed a summary, failed, were rejected or were discarded. It excludes
cancelled and unfinished jobs. `installed_without_wait` counts only summaries
installed without a join.

For each first wait reason (`threshold`, `overflow` and `requested`), `joined`
and total `waited_ms` include waits that ended in cancellation. A wait shorter
than a millisecond counts as a join. Serial calls have no wait entry.

## Cache tiers

A `fusor -p` run without delegation uses the short cache tier (five minutes
for Claude). Interactive chat and runs with delegation default to one hour
for Claude and the short tier for other models. To override either default,
set `providers.<id>.cacheTtl` in `~/.fusor/settings.json` to `short`, `long` or
a tier name. Anthropic accepts `5m` and `1h`, OpenAI accepts `30m` and `12h`,
and OpenRouter accepts all four. Fusor uses the model's corresponding short
or long tier. When the provider decides the lifetime, the only tier is `auto`.

`fusor stats` shows one column for each tier with writes in the session, in
the order `write 5m`, `write 1h`, `write 30m`, `write 12h`, `write auto`.
Every non-zero count is shown. A zero count is blank only if the model
doesn't support that tier or, for a provider subtotal, if none of its models
in the session support it. Provider subtotals and the total sum each column.
The total row always shows numbers.

Fusor reads older logs using the model's tier names, so a timed OpenAI
model's `5m` and `1h` writes appear under `30m` and `12h`. If a tier still
falls outside the model's family, the text output names the affected
session. `--json` omits this warning.

A miss after a prefix change is a cold resume on any tier. With the same
prefix, Fusor checks the logged tier for expiry. For `auto`, the provider
states no lifetime, so same-prefix misses count as unexpected. In both
cases the JSON `ttl` for `auto` is `null`.

In `fusor stats --json`, each model, provider subtotal and total has a
`cache_writes` object with token counts for non-zero tiers only, such as
`{"30m":1200}`. The same object appears for each model in `fusor.model_usage`
with `-p --output-format json`. The old keys are still present in 0.2.0 and
will be removed in a later release. `cache_write_5m` sums `5m`, `30m` and `auto` writes, and
`cache_write_1h` sums `1h` and `12h` writes.

The `-p` JSON result keeps the same split in `usage.cache_creation`.
`ephemeral_5m_input_tokens` and `ephemeral_1h_input_tokens` add up to
`usage.cache_creation_input_tokens`. With `--output-format stream-json`,
`model_turn` and `provider_error` events carry the log's `usage` when present,
with only `cache_writes` for writes. The final result line keeps its previous
format, with the two short and long sums in `fusor.model_usage`.

Even with `long` pinned, writes to a single-tier model count as `auto` and
go into the short sum, including writes logged as `1h`. For these models,
new turns and billed failures in older logs use the `auto` rate. In an old
custom price row, that rate comes from `cache_write_5m`. Completed turns
keep their logged cost.

[Back to the README](../README.md)
