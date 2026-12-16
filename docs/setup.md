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

## Launch banner

The first chat shows the Fusor logo, including when you use `--continue` or `--resume`.
In `~/.fusor/settings.json`, set `"launchBanner": "static"` to skip the animation
or `"launchBanner": "off"` to hide the logo. The default is `"animated"`. Typing,
pasting or resizing the terminal ends the animation immediately.

Colour and animation require `COLORTERM=truecolor` or `COLORTERM=24bit`. Otherwise,
or when `NO_COLOR` is nonempty, the logo is plain and still. Fusor skips it in
terminals smaller than 45 columns or 21 rows, with `TERM=dumb`, and in print mode.

[Back to the README](../README.md)
