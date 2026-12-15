# Keys and models

`fusor setup` finds your provider keys in the environment and in
`~/.fusor/credentials.json`, asks for each missing one with hidden input (Enter
skips it; `--non-interactive` never asks), and tests each key. When a stored key
is refused, it asks for a replacement (Enter keeps the stored one). It writes
the pairing to `lead.model` and `sidekick.model` in `~/.fusor/settings.json`
and prints where code will be sent. Keys you type are saved to
`credentials.json` with mode 0600; keys from the environment are never saved,
and Fusor refuses to read the file if group or others can.

## Update check

Interactive chat checks the crates.io index for a newer `fusor-code` at most once a day.
To turn it off, export `FUSOR_NO_UPDATE_CHECK=1` or set `"updateCheck": false` in `~/.fusor/settings.json`.

[Back to the README](../README.md)
