# Keys and models

When you start an interactive session in a trusted folder, pass `--trust` or
`--no-trust`, answer Yes or No at the trust question, or start in your home
directory (where Fusor asks no trust question), and Fusor finds no key, it asks
for Anthropic, OpenAI and OpenRouter keys in that order. A session without the
folder's files takes no key and no model from the folder. Input is hidden. Press Enter to skip a provider. An Anthropic key
alone is enough to start.

Fusor tests each key you type and saves working keys in
`~/.fusor/credentials.json` with mode 0600. If a provider refuses a key,
you can try again at the same prompt. If the provider is unreachable, Fusor
skips that key without saving it. With no working key, Fusor exits with
code 2. If a key passes its test but cannot be saved, Fusor exits with code 1.

At a key prompt, and while a key is tested, nothing you type is shown, and
what you type before a prompt appears answers nothing. This starts at the
trust question, so a key typed straight after answering it is not shown either.
Ctrl+C restores the terminal and exits with code 130. Ctrl+Z, Ctrl+Y and
Ctrl+\ do nothing there. If the terminal hangs up before the chat starts,
Fusor restores it and exits with code 129.

Fusor asks only when its input, output and error output are all a terminal.
With input or output redirected there is no interactive session at all: Fusor
says it needs a terminal, points to `fusor -p`, and exits with code 2. With
only the error output redirected (for example `fusor 2>log.txt`) and no key,
Fusor does not ask: it writes one line to the error output saying no key was
found and that this launch cannot ask, and exits with code 2. A lead that can
run alone still starts. If `~/.fusor/credentials.json` cannot be used (group or others can
read it, or it is not a JSON object of keys), Fusor says how to fix it when it
starts and exits with code 1 before asking for a key or sending one anywhere.
When a key in the environment lets Fusor start, the question about a model
that cannot run offers no row to enter a key until the file is fixed. If the
terminal cannot be opened to ask, Fusor says so and exits with code 2.

If your named lead can run but your keys give no default sidekick, the lead
works alone. Use `/status` to see why delegation is off.

If a model needs a missing key, has no price, or uses a provider this build
doesn't support, Fusor asks what to run. Each option shows where your code
goes and the input and output rates per million tokens. With only an OpenAI
key and no named lead, you can choose GPT-6 Luna alone or enter an Anthropic
key. No row starts marked. Use ↑ or ↓ or a number to mark a row, then
press Enter. Esc and Ctrl+C here quit with code 2.

Choosing models here leaves your saved defaults unchanged. The choice lasts
through `/clear` and `/resume`. A resumed session is offered only models at
its original provider and, on OpenRouter, at the same upstream vendor. When
`/resume` opens a session whose lead cannot run with your keys, or one at
another destination than the lead you chose, Fusor asks again and keeps the
sidekick, or the lead alone, that you chose before. The key option asks only for the missing key and saves it if it passes the check.

## Running setup

`fusor setup` finds your provider keys in the environment and in
`~/.fusor/credentials.json`, asks for each missing one with hidden input (Enter
skips it; `--non-interactive` never asks), and tests each key. When a stored key
is refused, it asks for a replacement (Enter keeps the stored one). It writes
the pairing to `lead.model` and `sidekick.model` in `~/.fusor/settings.json`
and prints where code will be sent. Keys you type are saved to
`credentials.json` with mode 0600; keys from the environment are never saved,
and Fusor refuses to read the file if group or others can. If setup cannot
save a key you typed, it says why and exits with code 1.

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
