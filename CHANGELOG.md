# Changelog

Notable changes to Fusor, newest first. Versions follow [Semantic Versioning](https://semver.org/).
Entries are written for people who use Fusor or script against it.

## [Unreleased]

### Added

- Run your own skills and commands in chat by typing `/name` and any arguments.
  Fusor reads command files from `.claude/commands` and `.fusor/commands`,
  yours and the project's, and the lead can use them like skills. They appear
  in the slash menu, <kbd>Tab</kbd> completion and `/help`. Built-in commands
  still take precedence. Typing the name is your approval, so Fusor asks
  first only if an `ask` rule covers it, and a `deny` rule refuses it. The lead's
  own use still asks unless a rule allows `Skill`.
- Skills and commands can include the output of shell commands, written as
  `` !`git log --oneline -5` `` or as a block that opens with ```` ```! ````. Each
  runs before anything is sent, as an ordinary `Bash` call with your permission
  rules. One from a project also needs your approval once and after each change to
  its file, unless the file's own `allowed-tools` covers it. The question shows
  the file, says how long approval lasts and warns that other values of
  placeholders such as `$0` may need permission. Even the same command can
  ask again after a task or takeover ends. Fusor checks each command before
  it runs. If a command is refused or fails, nothing is sent. Set
  `extensions.skillShell` to `false` to turn this off.
- The lead can name skills and commands in a task's brief. The sidekick or scout
  sees a short list of those and of the skills whose `paths` match the brief's files,
  and loads one when it needs it, with the same permission rules and questions.
  A name it cannot use is refused before the task starts. Scouts and queries cannot
  use one that needs a shell command.
- `/extensions` lists skills and commands by source, with what is on, overridden
  or skipped and why. Turn one off or on for yourself, or press `r` to pick up new
  and changed files without a new session.
- `fusor config` lists commands beside skills, and its JSON names the `kind` of each.

### Changed

- Type `/` to see your skills and commands first, followed by Fusor's.
  The menu underlines what you've typed. Move with ↑ and ↓, then press
  <kbd>Tab</kbd> to fill in the name or <kbd>Enter</kbd> to run it.
  <kbd>Esc</kbd> closes the menu and keeps your draft. While the lead works,
  the status row says so, and that <kbd>Ctrl</kbd>+<kbd>C</kbd> stops the lead.
  Without moving, completion and Enter work as before. When the menu closes,
  the conversation it covered is back in place.
- A message that comes back to the prompt, because you interrupted the lead
  or it was refused, is shown before <kbd>Enter</kbd> can send it again.
- `/extensions` shows each entry's state and description beside its name.
  The marked entry's details and file appear below the list and stay there
  when you press `r`. In a narrow window names keep their room before
  descriptions.
- `/resume` lists sessions by their first prompt, with time and cost lined
  up on the right. A session that cannot be resumed says why in full when
  you mark it, and a short window lists fewer others. The slash menu and
  `/resume` leave a blank row above the list when space allows.
- In `/model` and on first run, the Uses row shows the account followed
  by the exact model. Picked names are bold. The open column, selected
  effort and keys are blue. In a narrow window, press <kbd>Tab</kbd> to
  see the other roles. Short windows give up blank rows first. In chat the
  list and the keys stay in place while you move between models.
- The bar beside a new question draws down once in about a tenth of a
  second. The question and its keys appear immediately. In
  `~/.fusor/settings.json`, `"launchBanner": "static"` now stops motion
  in the logo, the working spark and the question bar. `"off"` also hides
  the logo.
- A new chat shows which models are working, who pays and where your code
  goes, including the host of any configured gateway. Project model choices
  and explicit overrides stay visible. The empty prompt suggests how to
  begin. Use `/status` to see where each model was set and how delegation
  works. Scouts read this folder as it is. Delegated edits use a private copy.
- Long lists of startup warnings appear above the models, with a count and
  a preview. `/status` lists all current file problems, even after `/clear`.
  New and resumed chats keep the roles and code recipients next to the
  prompt when the window cannot hold everything, also when you type during
  the banner.
- Startup counts only skills and commands that are on. If none are on, the
  row disappears unless something needs attention in `/extensions`. With
  `--continue` or `/resume`, the counts reflect the reopened session.
- Before a resumed sidekick starts work, Fusor shows project settings that
  affect cost and any ChatGPT plan limits that apply.
- `/clear` says that a new chat is starting while it gets ready, then marks
  it with a single line. Startup details repeat when they change, including
  when an unsaved choice ends and a model returns or drops out. Fusor skips
  notices you've already seen in this run and still shows questions and
  reminders about the new session.
- Chat counts changed lines even when their contents are hidden. Approval
  previews mask secrets that span lines on either side of a change, and the
  question says so when the whole change is masked. Code that only names a
  private key's header no longer hides the lines after it. Text there that
  looks like part of a key stays hidden, and in an answer the lines appear
  once the passage is complete. Diffs
  mark changes to tabs, trailing spaces and line endings in the gutter,
  keeping the marks distinct from file contents even without colour.
  Each change has one line of context.
- A thin bar marks command output and explanations in chat. Long output
  keeps the first two and last two lines in view. Press Ctrl+O to see the
  rest. Output cut for its size says so and gives its full size. Blocked
  commands and failed commands say which happened and why, and a command
  you interrupt shows as stopped.
  Chat shows a refusal comment once, with secrets masked. It keeps sizes,
  commit hashes and spacing intact even when you decline a delegated step.
  Reopening a long failure keeps its exit code and first diagnostics in view.
- Answers in chat use bold headings and show code without fence marks.
  Inline code keeps its backticks when the terminal can't show a background
  tint. Indented code keeps its backticks, and wrapping a code line adds
  no spaces. Chat checks for secrets across formatted lines before wrapping.
- Chat shows a resting spark and elapsed time once the lead finishes,
  including any work it waits for. Turns under a second and turns without
  a known duration have no closing row. On resume, chat omits timings when
  the record cannot distinguish a queued message from a new request.
  A mistyped slash command suggests a close match or points to `/help`
  and confirms that nothing was sent.
- Before merging a sidekick's change, Fusor shows the task title, the
  edits to the files that need your approval and why each one needs it.
  It counts the other files in the merge and names them where they fit.
  The preview identifies submodules and shows link targets when both
  versions are readable as text.
  Fusor explains unavailable previews and says when a reason for review
  belongs to an earlier version. Your yes covers the whole merge in
  Fusor's private copy.
- Chat counts changes waiting for your folder. You can keep typing or
  press Tab to review a change, apply it, revert it or leave it for later.
  The folder question lists the files in the change and any other names
  from the last write plan, even after a retry or resume. Apply and
  Revert warn when other queued changes could reach your folder. Press
  `v` to see those changes and their known files. If another change joins
  the queue, Fusor redraws the question before accepting your answer.
  Your draft stays intact while either question is open. The revert
  question explains what Fusor would try to restore and fits at 60×14
  even for a change spanning many tasks.
- Chat leaves room around the reminder above the input and skips repeated
  queue and hold notices. Resumed and read-only chats explain why each
  change is waiting. Changes still in the queue get a line in live chat
  after about five seconds without progress, or as soon as a failure is detected.
- In chat, the task list now starts just under the input rule or one row
  below a question. It takes space only while tasks are listed, so enabling
  delegation leaves startup notes in view. A bold question mark shows
  which task needs your answer.
  Titles, states, times and costs line up. At 60 columns the list leaves
  out costs. Each task names its model only if it differs from the current
  sidekick. At 80×24, three running tasks leave eight rows for the answer.
  In terminals 18 or 19 rows high, a short answer stays visible when it finishes.
  Task titles keep their spacing in the list, questions and chat. Chat
  hides secrets in titles, messages, task IDs, plan reasons and file names
  shown for held changes, including in `/land`.
- Chat and resumed sessions show short lines for handovers, reviews, retries
  and failures. Chat puts these lines in order with queued messages and tool
  results, even when it falls behind. A failed log write no longer leaves
  later task updates waiting for a message that never arrives.
  Each restart appears once, with a reminder if it fell outside the replay.
  Chat says a change was checked only when checks passed on that patch.
  Chat leaves out withdrawn scout reports on redraw and exit. As soon
  as a scout is cancelled or abandoned, chat also drops its pending
  notes, sources and quotes.
- A merge in Fusor's private copy and a change applied to your folder have
  separate lines. Quitting during an apply no longer repeats an outcome
  already shown in chat. Chat names affected files in write and restore
  errors, explains why a diff was withheld and when a person must decide,
  and lists any changes to revert first. Use `/land` for the details of
  a held change.
- Slash commands that write a report or note in chat now appear above it,
  like `› /status`. Arguments appear on one line with secrets redacted.
  For `/cost`, the command appears right away and the report follows when
  ready. A command entered during a resize and its report each appear
  once. These rows stay out of the model's input and resumed chats.
- When a skill or project command asks permission, the line you typed
  appears above each question while you answer. In a short window the
  question takes priority. If you decline or interrupt, or if the command
  fails, your draft returns to the input. Messages enter chat only when
  sent, in the same order you see on resume, even after a critic review.
  Fusor checks for secrets before and after formatting text in chat, the
  queue and the resume list.
- The two status rows keep the current action and its keys on the left and
  the session cost on the right. The second row names the mode and sidekick.
  It shows pending lead changes when space allows. Keys dim while temporarily
  ignored. The footer and `/status` mark partial spend, including after resume.
  The lines around the input use a quieter grey when Fusor knows the
  terminal background and can use true colour.
- `/status` groups model settings, session details and code destinations,
  with the session ID and profile last. It names models still receiving code
  from running tasks and the host and port of a configured API gateway.
  It explains why delegation is off. If you chose no sidekick, it shows
  how to choose one. A plan limit can still prevent delegation. It also
  shows enabled skill and command counts, Sandbox and Auto reviewer.
- `/cost` shows one session total and the amounts for each role and model,
  including earlier models and scouts. It distinguishes providers, keeps
  fractions of a cent and shows the current payer alongside earlier plan
  or API key use. Models and charges reflect when you asked. If records
  are missing or disagree, it explains why the total is incomplete and
  shows the known amount. A missing lead log leaves metered lead and critic
  charges unknown. If one scout's receipt is missing, the model's subtotal
  shows how much the other scouts spent. A scout that started after you
  asked leaves that subtotal unchanged. Spend known only from task
  checkpoints appears under `Unattributed`. You can keep typing or
  interrupt the lead while the report loads.
- When Fusor asks permission, a card shows who is asking, why and what each
  answer covers. For an edit, the file name and line counts head the diff
  when a preview is available. A request to delete a symlink shows the
  link and where it points, without a diff of the target. A lasting
  approval (`a`) can stop some questions even when others remain. The card
  names the commands when it can, including `git subtree push` when
  `-P src` comes before `push`. If the action is unclear, it says `git subtree`.
  It warns when rules leave out wrappers, redirects or prefix assignments.
  For a sidekick, choose the task or the whole session when both can
  benefit. If a session approval stops the lead's question
  but the sidekick will still ask, the card says so. The hint shows
  <kbd>Enter</kbd> only when the whole selection is visible.
- **`n` now says no at once**, like <kbd>Esc</kbd>. To give a reason, press
  <kbd>Tab</kbd> first, type it and press <kbd>Enter</kbd>. If a question
  interrupts your typing, you can finish your sentence. Letters, Backspace
  and pastes keep editing your draft until you pause. When you answer or
  a question is withdrawn, queued keys and pastes from that card cannot
  edit or send your draft or act on a menu or dialog behind it. Each
  restarts the next question's one-second pause. You can keep typing your
  reason as soon as it reappears after a resize. Only plain keys or keys
  with Shift can answer, so Alt+A cannot grant permission.
- `allowed-tools` in a skill now lets the tools it lists run without a question while
  the skill is in use, as in Claude Code. It used to limit the skill to those tools.
  Patterns such as `Bash(git *)` work, where Fusor used to skip the file. Tools it
  does not list follow your rules, and your `deny` and `ask` rules come first. To
  block tools, use `disallowed-tools`. This holds for a project's skills too, so one
  can let its own commands run without asking once you trust the folder. The managed
  setting `allowManagedPermissionRulesOnly` limits it to managed skills. The chat,
  `/extensions` and the question before the lead uses a skill say what runs without
  asking.
- With `-p`, a prompt that starts with the name of a skill or command runs it, and
  needs an allow rule for `Skill`. If it cannot run, Fusor exits 1 and sends
  nothing. These prompts used to go to the lead as text, as others that start
  with a slash still do.
- The session store moves to schema 10 when this version opens it. Fusor 0.8.0 and
  older refuse it from then on.
- Chat text breaks between words, and the next row starts under the first word.
  Shortened text ends a word with `…` when the first word fits. Diffs put the
  line number beside the `+` or `-`, and a wrapped line continues under its code.
- Each colour in the chat has one meaning. Orange means Fusor needs you, and nothing
  else is orange. Blue marks where you can act: keys, the prompt, the marked choice,
  and commands and links. Labels such as `Lead:` are dim. The working spark, modes, headings
  and the answer's dot no longer use those colours.
- Fusor asks your terminal for its background colour once at startup and waits
  up to a fifth of a second. With an answer and true colour, dim text is grey
  and diffs shade additions green and removals red. Without an answer, Fusor
  still uses `COLORFGBG` to choose colours for a light background.
- Ordinary code in answers and diffs uses your terminal's own text colour.
  Without true colour, code has no syntax colours. Code in a sentence keeps
  its backticks.
- An unknown slash command in chat now suggests the nearest name.
- `deny` and `ask` rules such as `Skill(skill:deploy)` and `Skill(deploy:*)` now
  cover that skill, also when the lead uses it. They used to match nothing.

### Fixed

- If a file changes after you approve a merge, Fusor shows the new diff
  for that file and asks again. If another task edited a script you
  agreed to make executable, the preview explains that only permissions
  will change. It shows how the text differs from the version you
  approved, or the current text if that version is unreadable. Fusor keeps the text
  hidden if a task flagged the file for a secret, even after a restart.
  When you resume an unfinished merge, because Fusor stopped during that
  second question or you approved it in an older version, Fusor asks once
  about the files as they would merge now. It honors
  your latest refusal even if you gave it in an older version.
  In unattended runs, `--approve-exec-config` still covers every version
  of the file, including after a restart.
- With delegation on, chat shows a streaming answer even when new text
  keeps arriving. A permission question follows the text already queued.
- A reviewed answer gives back its extra screen space when it appears.
  Interrupting the lead later no longer marks that answer as unfinished.
  A short `/model` warning keeps the chat at its usual height with tasks listed.
- Resizing chat no longer repeats a line that just finished or a command
  shown while Fusor waits to verify a scout report.
- In a plain folder or a Git repository with no commits, Fusor could put a landing
  on hold with `SnapshotFailed` while cleaning up a finished task. It now rechecks
  the directory if a Git ref or lock disappears during the snapshot.
- `fusor setup` on a terminal no longer shows a key typed or pasted just before a key
  prompt or while a key is checked, and what you type before a `[y/N]` question appears
  no longer answers it. While setup is not asking such a question, Ctrl+Z and Ctrl+\ do
  nothing; Ctrl+C still ends it.
- A signal that arrives just as a key prompt, a question, the model screen or the chat
  opens no longer leaves the terminal without echo, in `fusor setup` and at launch.
- `kill` ends a Fusor that is stopped or in the background while it is starting. It used
  to stay stopped.

## [0.8.0] - 2026-12-23

### Added

- A new chat with no saved lead or sidekick opens with the `/model` screen: the
  lead, sidekick and critic side by side, with list prices and an effort scale. It
  opens with a suggestion marked, and names where each model sends code and who
  pays. Enter saves your picks to `~/.fusor/settings.json` and starts the chat. `s`
  uses them for this run only: for the first chat and those `/clear` starts, until
  you exit or save others with `/model save`. Esc starts the chat as it is, or quits if it has no
  lead to start with or a critic that is set would stop it. It replaces the list of
  pairs and its **Not now** row, the question about a new destination, and the
  question that offered GPT-6 Luna alone. That question could also ask for an
  Anthropic key. Run `fusor setup` to add one.
- `fusor setup` shows the same screen after it has tested your keys. A saved model
  is marked and stays unless you pick another, and one that cannot run says why.
  Suggestions from Claude Code name the file they come from. Enter only saves, and
  Esc leaves your models as they are. The keys you typed stay in both cases.
- Change the sidekick in a running chat, with `/model sidekick NAME` or from the
  Sidekick column of `/model`. Its next attempt uses the new model, and an attempt
  already running finishes on its own. Fusor asks first if code would go somewhere
  new or if there are unfinished tasks, and says which finish, restart or stay. A
  task stuck on a rate limit, or paused by its provider, restarts if the change
  removes the cause. This also works for a sidekick that `--sidekick-model` or a
  `--settings` file chose, but not one set by managed policy.
- Choose None for the sidekick in a running chat, in the Sidekick column of
  `/model`, with `/model sidekick none` or with a pair such as `/model opus+none`.
  The lead is told to do the work itself, new tasks are refused, and what the lead
  may do without asking stays the same. Finished work can still land. If a task is
  unfinished, Fusor names it and waits for it to finish or be cancelled. Pick a
  sidekick to delegate again. Fusor asks first if it would send code anywhere the
  lead does not. `/model save` saves None only if you chose it.
- `/model A+B`, as in `/model astra+terra`, sets the lead and sidekick with one
  question. If either model cannot run, neither changes.
- Change the effort of the lead and sidekick together in a running chat, with
  `/effort low`, `medium` or `high`, or on the new scale under the columns of
  `/model`. `/effort` alone opens that scale. The change starts with the lead's next
  request and the sidekick's next attempt, and restarts nothing. Fusor says when
  the lead's next request may re-read the whole conversation. A sidekick you
  choose later keeps the effort you set, and `/model save` saves it as
  `pairEffort`. An effort set by managed policy stays.
- `/status` and `/cost` name the sidekick in use and its effort, and the status line
  names the sidekick where it fits. Their profile line follows the models in use. `/status` also
  lists any other destination that unfinished tasks still send code to.

### Changed

- `fusor setup` no longer takes typed model names or `e` to edit. On a terminal that
  cannot draw the model screen, it asks `[y/N]` before it saves its pair. With OpenAI
  as your only access it now offers GPT-6.3 Astra with GPT-6.1 Terra there and on
  piped input, and saves neither without a yes. With Anthropic and OpenAI access it
  offers GPT-6.1 Terra as the sidekick if OpenAI does not list GPT-6 Luna. If only one
  model is left, it offers that as a lead that works alone. `--non-interactive` still
  offers none of these.
- `fusor setup` treats a saved lead or sidekick as one that cannot run if Fusor
  refuses the alias it names. It says why and exits with code 1. `--non-interactive`
  does so too, and then saves none of the other settings from Claude Code. Before, it
  named the built-in model and exited with code 0, and the next launch stopped.
- Setup saves the settings from Claude Code that are not models on an answer of
  their own, before the model screen. What you leave there, or on the screen with
  Esc, is shown again by `fusor setup` only. A No there holds even if you then press
  Ctrl+C on the screen. An effort left alone on the screen is saved for
  the lead alone, as `effortLevel`.
- At a ChatGPT plan limit, the notice names `/model sidekick`, which lets the chat
  delegate again on a sidekick off the plan.
- `/model` opens one screen with the lead, sidekick and critic side by side, with
  list prices. `/model critic` and `/model sidekick` open it on their own column.
  Space picks, Enter uses your picks in this chat, and one question covers every
  role you change. The screen replaces the list of leads by provider, with its
  filter and number keys, and the separate critic list. Models priced only in
  `~/.fusor/prices.json` are no longer listed. You can still type their names.
- You can now change a critic in chat when `--critic-model` or a `--settings`
  file chose it. The flag still wins when you resume.
- A lead or critic set by managed policy cannot be changed in chat. `/model` used
  to move a lead that policy had set.
- `/model critic` asks before a critic sends code somewhere new, whether you type
  a name or pick one. The question names the model, where code goes, who pays and
  what the critic will see. Press Esc to keep the critic you have. A critic at the
  destination already in use changes at once, and a trusted repository's critic
  still starts without a question.
- `--continue`, `--resume` and `/resume` start on the last lead the session
  used, including one you chose with `/model`. They used to go back to its
  first lead, which could send the conversation back to an earlier provider.
  `--model` still overrides the last lead. If that lead has lost its key,
  price or place on your plan, chat asks what to run and `-p` stops.
- A resume also takes the last sidekick, or None, that you chose in chat with
  `/model`, under the same rules. Managed policy, `--sidekick-model` and a
  `--settings` file still come first, for that launch only. Pick the sidekick in use
  with `/model` to keep it for later resumes. One you picked for a new chat without
  saving it, with `s` or when Fusor asked what to run, is kept too. Otherwise the sidekick comes
  from your settings as before. An effort you set in chat is not
  restored.
- If a session's sidekick cannot run on resume and you choose the lead alone, later
  resumes start alone without asking until the sidekick can run again, and say why it
  cannot. `/model save` does not save that as None.
- A resume without delegation now names every task the session left unfinished, not
  only the ones a crash interrupted. With `-p` they are on stderr and in
  `fusor.unfinished_tasks`.
- Opening the session store upgrades it to schema 8 for a sidekick turned off in
  chat. This version reads earlier sessions. Older versions refuse to open the
  upgraded store.
- A resume with `--model` is refused if it would send the conversation to a
  provider, or an upstream vendor on OpenRouter, other than the last one. The
  session's first provider used to be allowed, and so was any vendor on
  OpenRouter. Resume without `--model` and use `/model`, which asks first.
- A lead set by managed policy now applies on resume too, ahead of `--model`.
  While it does, a session last on another provider, or another upstream
  vendor on OpenRouter, cannot be resumed. That includes a session you moved
  there with `/model`.
- With OpenAI as your only access, by API key or ChatGPT plan, chat now suggests
  GPT-6.3 Astra with GPT-6.1 Terra instead of GPT-6 Luna alone. Nothing runs until
  you answer, and `-p` still needs a named model or a saved one.
- If you have an Anthropic key and a ChatGPT plan without GPT-6 Luna, a new chat
  says so and suggests GPT-6.1 Terra as the sidekick, or none when the plan lacks
  Terra too. Until you choose, the lead works alone. Fusor does not replace the
  missing model with one that an API key pays for.
- After `/model save`, `/clear` starts on what you saved until you exit, even beside a
  model flag, `--effort`, a `--settings` file or a repository setting. It used to go back
  to those, or to the models you had chosen when Fusor asked at launch. The list now says
  which files set another model again after this run.
- When a session you resume cannot run its own lead or sidekick, the models you choose
  are for that session only. They used to carry over to the next `/clear`.
- `/model save` says so when the chat has no sidekick and the sidekick setting stays as it
  is, and how to save None.
- When Fusor asks at launch about a model that cannot run, your answer holds for new chats
  until you exit, and comes before flags and settings files. `/clear` and `/resume` do not ask
  about it again. A model that the question was not about still comes from its flag or file.
- When Fusor asks for another critic in a new chat, `/clear` keeps your answer until you
  save another or exit. It used to ask again in every new chat. A session you then resume
  without a critic of its own has none, and Fusor says so.
- `/model save` for the repository no longer says that saving failed when the models were
  saved and only `.gitignore` could not be updated.
- After you replace a saved model that cannot run, chat starts at once. It used to
  ask about defaults as well.

### Fixed

- When Fusor could not take a snapshot and no file edits were recorded, a skipped
  critic review said there were no safe changes to review. It now says that there
  was no snapshot and that command changes may be missing.
- A ChatGPT plan that lists GPT-6.3 Astra but not GPT-6 Luna no longer stops the
  launch. Chat offers the models your plan lists. If the list cannot be read,
  Fusor says so and offers no model on the plan.
- Making the window taller could erase the last lines of the conversation, most
  often when dragging a tmux pane border. The chat now redraws once the size has
  stayed the same for 0.3 seconds.
- A key could answer a question that was not on screen yet, or one that had just
  taken the place of another. A `y` could then approve a command nobody had seen,
  or confirm a revert. An approval, a revert and the quit dialog now take an answer
  only once they are drawn, and an approval that replaces another waits for a pause.

## [0.7.0] - 2026-12-22

### Added

- A critic, a third model that reviews finished work in chat and `-p`. The lead
  checks its findings before you see the answer. It is off until you name a model
  or `auto` with `--critic-model`, `critic.model` in settings or `/model critic`
  in chat. By default the critic gets the goal, the redacted diff with surrounding
  code, the commands and how they ended, and the lead's draft answer. Command
  output is sent only for read-only commands that name permitted files. Use
  `--critic-depth diff` to send only the goal and the redacted diff. `/status` and
  `fusor config` show the critic, and `fusor init` can share your choice.
- Type `/model save` to start new sessions with the lead, sidekick and critic in
  use, for you or for a trusted repository.
- Use `fusor -p PROMPT --resume ID` to continue a session unattended. The
  launch lists the roles and destinations before any waiting task restarts.
- A sidekick can edit in a trusted folder without a repository or before
  the first commit. Fusor uses Git to keep private history outside the
  folder and leaves staged changes alone. Use `fusor land diff <landing>`
  to inspect the saved change, even if the folder or its history changed.
- The lead can search and load local skills in chat and `-p`. A short index
  keeps unused instructions out of requests. Run `fusor config` to see which
  skills are available and where they came from. Shell substitutions and
  direct slash commands are still unavailable.

### Changed

- Opening the session store upgrades it to schema 7 for folder and Git
  identities and critic records. This version reads earlier sessions.
  Older versions refuse to open the upgraded store.

### Fixed

- On macOS, interrupting a command could leave a process it had just started
  running. That process also made Fusor refuse to finish a takeover until it
  ended. Fusor now keeps killing the command's processes until none is left.
- If Fusor is killed while it prepares a private copy or a sidekick's
  checkout, the resumed session clears the unfinished setup and starts it
  again. A sidekick no longer runs in a checkout that was cut off partway,
  where missing files could look like deletions. If the clearing fails,
  answering the task tries it again. The lead can no longer take over a task
  whose checkout was never set up.

## [0.6.0] - 2026-12-20

### Added

- Chat and `-p` stderr show the scout's question, sources, checked quotes and
  omissions. Resume shows dated results without repeating commands. Use
  `fusor config` to check whether scouting and delegated edits are available.
- Run `fusor init` in a trusted repository to review and save the current
  models, explicit shared effort and level in `.fusor/settings.json`. It
  preserves shared models you cannot run and updates the root `.gitignore`
  when needed. Use `fusor init --yes` to save without a prompt.
- `fusor config` and `fusor config report` show each setting and permission
  rule with its source, explain skipped repository models and list unused
  Claude Code keys by file. Both `fusor config` and `fusor init` account for
  pending imports without saving them. The JSON report keeps its existing fields and
  adds `effective`, `skipped_models` and `unused_claude_keys`.
- Commits and pull requests that Fusor's models make for you now name Fusor:
  commit messages end with `Co-Authored-By: Fusor <noreply@fusorcode.ai>` and
  pull-request bodies with `🤖 Generated with [Fusor](https://github.com/ccf/fusor-code)`.
  Set `attribution.commit` or `attribution.pr` in any Fusor settings file to replace
  the text, or to `""` to turn it off. `fusor config report` shows both and where
  they came from. A Claude Code opt-out (`includeCoAuthoredBy: false` or an empty
  attribution field) carries over once. This changes the lead's and sidekicks'
  system prompts, so the first request after upgrading writes a new cache prefix.

### Changed

- In a repository with history, an ordinary question now goes to a live
  scout by default. It can see untracked files, changes made after the task
  started, and permitted logs and command output. Previously, a private
  query saw a snapshot. The lead can still set `private: true` to ask about
  a proposed change in the private copy.
- If a sidekick selected by your settings or by default cannot run, Fusor
  explains why and starts the lead alone, including in repositories with
  history. In a supported checkout, an unavailable sidekick required by
  `--sidekick-model` or managed policy still needs a decision in chat and
  stops an unattended run with exit code 2.
- In a trusted folder without Git history, including one with no repository,
  Fusor now uses your configured or default sidekick for read-only scouting.
  Files previously sent only to the lead's provider can now also be sent to
  the sidekick's provider. To keep the lead alone, pass `--no-delegate` or
  set `sidekick.model` to `"none"`. If the sidekick cannot start, Fusor
  explains why and runs the lead alone.
- Scripts matching the reason text in `fusor.delegation` in `-p` JSON
  should expect the actual reason delegation is off. For example, before
  the first commit, `--sidekick-model none` now gives
  `off: --sidekick-model none` instead of
  `off: <root> has no commits yet; delegation needs a commit to start from`.
- An unattended run with delegation enabled used to stop with an error if
  you omitted `--land`. Now `fusor -p` holds merged sidekick edits for you
  and exits 7 if there is a held landing. Questions need no landing choice.
  Use `--land in-place` to apply merged edits. The lead still edits your
  files directly.
- Opening the session store upgrades it to schema 5 for scout observations.
  This version reads earlier sessions. Older Fusor versions refuse to open a
  store once this version has opened it.

## [0.5.0] - 2026-12-19

### Added

- Keep overrides for one trusted repository in `.fusor/settings.local.json`.
  It takes precedence over the shared `.fusor/settings.json`. Both files
  count in the folder trust question and checks for new allow rules.
- Fusor now reads `pairEffort` from your personal `~/.fusor/settings.json`
  and both repository files. It requests effort for both roles and wins
  over `effortLevel` in the same file. `--effort` applies only to the lead.
- The opening chat and `-p` stderr show each role's model, what chose it
  and who pays. They also name the file behind a project's effort and level.
- Choose GPT-6.3 Astra (`astra`), GPT-6.2 Sol (`sol`) or GPT-6.1 Terra
  (`terra`) as lead or sidekick with an OpenAI key or a ChatGPT plan that
  lists the model. GPT-6 Luna now has the short name `luna`. Run
  `fusor --model astra --no-delegate` to start Astra alone, or switch the
  lead in chat with `/model astra`. Default pairs are unchanged.

### Changed

- **Fusor brings Claude Code defaults across once.** On upgrade, before the first
  request that depends on a setting, Fusor names the old value and its source,
  saves it to `~/.fusor/settings.json` and reports what it saved. In `-p` this
  happens without prompting and the notice goes to stderr. Folder choices stay
  with their trusted repository. Change the lead, effort, compaction, dollar
  cap and model aliases in Fusor from now on. Only permission rules and mode
  follow edits to Claude Code settings. On first launch or in `fusor setup`
  you can review the proposed defaults before saving.
- In chat, typed commands such as `/model opus` now use `modelAliases`.
  Your personal alias overrides the matching environment variable.
- Fusor matches imported folder choices by the repository's full path.
  A new worktree or a moved repository does not inherit the old path's choices.
- Effort and the compaction window in `.fusor/settings.json` now take
  precedence over `effortLevel` and `autoCompactWindow` in
  `.claude/settings.local.json`.
- **A trusted repository can now send your code to a different provider or
  OpenRouter vendor without asking again.** Both repository Fusor files can
  override personal models with `lead.model` (or `model`) and `sidekick.model`,
  including `"none"` for a solo lead. This applies to scripts too, even if the
  new model costs more. Check trusted projects before upgrading.
- In a Fusor file, `model` now works like `lead.model`. If you have an OpenRouter
  key and no Anthropic key, Fusor routes a bare Claude name such as `haiku` in settings
  through OpenRouter. The flag `--model haiku` still selects Anthropic.
- When a repository model has no price or you lack access to it, Fusor
  explains each skipped choice and tries the next source for that role.
  After the local file it checks the shared file, then your personal choice,
  then the default if you have no personal choice. A repository cannot
  switch your plan to an API key.
- Managed `effortLevel` and `profile.level` now outrank `--effort` and
  `--level`, respectively, in both new and resumed sessions. Managed
  `model` outranks `--model` in a new session.
- On resume, only `--model` can override the session's original lead.
  A trusted repository or a `--settings` file can now set `sidekick.model`
  (including `"none"`) and `pairEffort` for the resumed session.
  `.fusor/settings.local.json` can also set `effortLevel` and `profile.level`.
- A `--settings` file now outranks your personal file for `model`,
  `effortLevel` and `profile.level`. Fusor now reads `lead.model`,
  `sidekick.model`, `pairEffort` and `profile.level` from that file.
- Setting `sidekick.model` to `"none"` in your personal file now starts a
  solo run. Fusor used to stop at launch.
- When `--sidekick-model none` turns off delegation, the `fusor.delegation`
  field in `-p` JSON reads `off: --sidekick-model none`.
- The `/model` list order and digit shortcuts have changed. OpenAI now lists
  Astra, Sol and Terra above Luna. The OpenRouter rows are now Opus, Haiku,
  then Luna. Check the number beside a model before using its digit key.
- `openai:astra`, `openai:sol`, `openai:terra` and `openai:luna` now select
  GPT-6.3 Astra, GPT-6.2 Sol, GPT-6.1 Terra and GPT-6 Luna respectively.
  Fusor previously treated the text after `openai:` as a literal ID.
- When you override a current model's price in `~/.fusor/prices.json` and
  omit `context_window`, automatic compaction uses the model's built-in window.
- In sessions without a dollar limit, the lead can keep working while it
  summarises earlier messages. Chat shows `Conversation compacted` when the
  summary takes effect. Even an unused summary can cost money or use ChatGPT
  plan allowance. Set `"autoCompactBackgroundEnabled": false` in
  `~/.fusor/settings.json` or a `--settings` file to wait until the threshold
  before starting automatic compaction.
- Run `fusor` without arguments and answer the folder trust question if it
  appears. If you have no key or usable sign-in, press Enter to **Continue
  with ChatGPT** or choose one provider's key. Fusor checks and saves that
  key, or confirms your sign-in, then continues to model choices and chat in
  the same terminal. A plan alone lets you run GPT-6 Luna solo. You can
  also add an Anthropic key there and save a pair.
- Fusor discards typing during a key check or sign-in so it never reaches the chat.
- Opening the session store upgrades it to schema 4, even before the first
  compaction. Versions 0.1.0 through 0.4.0 refuse a schema 4 store. Close
  older copies before upgrading. Existing logs, journals and blobs stay as written.
- In `-p --output-format stream-json`, `compaction_started` adds `model`,
  `access` and `background`. Its `seq` identifies the compaction. A summary's
  `model_turn` or `provider_error` carries `compaction.id` and `compaction.messages`.
  `history_replaced` carries the same `id`. An unused attempt ends with
  `compaction_closed`, its `id` and `disposition`. Both endings can carry
  `join_reason` and `waited_ms` for a foreground wait.
- `fusor stats --json` includes `compaction_waits` only for sessions with
  completed background compactions. It gives `completed` and
  `installed_without_wait`, plus `joined` and `waited_ms` under `threshold`,
  `overflow` and `requested`.
- For compactions logged by this version or later, `fusor stats` no longer
  counts an interrupted summary in `compactions_failed`. The `Compactions:`
  line also shows the cost when both the installation and failure counts
  are zero.
- `fusor login` now tries to open your browser on a local desktop and
  still prints the sign-in URL. Use `--no-browser` to open it yourself.
  Over SSH or on Linux without a display, Fusor skips the browser.
- `fusor login` goes straight to the sign-in URL unless a setting needs
  attention. The success line changed from `Signed in as <email>.` to
  `Signed in with ChatGPT.` The reminder beginning
  `Your ChatGPT sign-in takes precedence over your OpenAI API key.` and
  `Previous tokens revoked.` now come before it when applicable. When the
  plan is ready, the usage notice follows, then `Run fusor to start.`
  If `providers.openai.baseUrl` blocks plan use, gateway guidance follows
  the success line instead.
- `fusor login --help` adds two lines.

  ```text
  Fusor saves your sign-in to ~/.fusor/chatgpt-auth.json.
  Run fusor logout to remove it.
  ```

- Runs with ChatGPT plan access replace the old stderr notices, including
  `fusor: ChatGPT plan turns are outside dollar budgets. …`, with the
  following lines before work starts. The second appears only with a
  dollar budget, including zero.

  ```text
  Fusor uses your plan's allowance, and your credits if you allowed that in ChatGPT. Set a limit at https://chatgpt.com/settings/usage.
  Your dollar budget does not count ChatGPT plan turns.
  ```

  When you sign in at the start screen, the usage line appears with the
  sign-in confirmation on stdout. Only the budget line, if applicable,
  goes to stderr. `-p` stdout, JSON fields and `fusor stats` are unchanged.

### Fixed

- The status row and `/status` show the conversation's context use after compaction
  and on resume. A `~` marks estimates until the next answer. Automatic compaction
  counts new messages, including tool results, before the next request.

## [0.4.0] - 2026-12-18

### Added

- `fusor login` prints a URL for you to open. Fusor does not open a browser.
  Confirm the account in the terminal. `fusor login --status` shows which
  access a launch would use. `fusor logout` signs out.
- Signing in on a machine whose unattended jobs use `OPENAI_API_KEY` moves
  those jobs to the ChatGPT plan by default. Pass `--openai-auth api-key`
  for metered access on one run or set `providers.openai.auth` to `"apiKey"`
  in `~/.fusor/settings.json` to keep using the key across runs.
- Even a job with only an Anthropic key changes if it uses the default pair.
  After sign-in, GPT-6 Luna replaces Haiku as the sidekick and code goes to
  OpenAI on the ChatGPT plan. Pass `--openai-auth api-key` or
  `--sidekick-model anthropic:claude-haiku-5-5` to keep the old pair.
  When the sign-in ends, jobs that rely on the plan exit 2 at launch.
- Scripts can see `sign_in_ended`, `plan_limit`, `billing: "plan"`,
  `request.max_tokens: null`, `fusor.plan_usage` and `fusor.plan_access`.
  `fusor stats --json` puts plan rows in `plan_models`.

### Changed

- If Fusor cannot read `~/.fusor/settings.json` and this machine has a ChatGPT
  sign-in record, Fusor exits 2 at launch. Fix the file or pass
  `--openai-auth chatgpt` or `--openai-auth api-key`. Without a sign-in record,
  Fusor warns and continues as before.
- Opening the session store upgrades it to schema 3, even on a key-only run.
  Versions 0.1.0, 0.2.0 and 0.3.0 refuse a schema 3 store. Close older copies
  before upgrading. Signing out does not make the store readable by them again.
- Delegated tasks now appear below the two status rows in chat. Each row
  shows the sidekick model, state, elapsed time and reported output tokens
  across that task's attempts. `Delegation: Off` appears when a journal
  failure, a loss of plan access or a failed policy check stops the
  supervisor from taking new tasks.
  If a session log write fails, the live token count can be higher than
  the count recovered when you resume.

### Fixed

- The session picker, chat and startup questions now open and resize even
  when a terminal is slow to report the cursor position or never replies.
  On a terminal that never reports its cursor, growing the window can draw
  over a few transcript rows, which stay in the session and return on redraw.
  If the rest of a cursor report arrives more than 500 ms after its Escape,
  Fusor can treat it as typed input.

## [0.3.0] - 2026-12-17

### Notes for this release

- Changing the lead to a model at another provider with `/model` has not yet been run
  against the live OpenAI or OpenRouter services. Only the Anthropic path has run against
  a live key.
- The trust file `~/.fusor/trust.json` now holds a record per remembered folder. Version
  0.2.0 ignores those records and drops them the next time it writes the file, and it
  takes no lock, so do not run 0.2.0 and 0.3.0 side by side on one account.
- A session started without a folder's files (the No answer, `--no-trust`, or the home
  directory) writes a journal entry that 0.2.0 cannot read. Do not resume such a session
  with 0.2.0.

### Changed

- Two brighter rows below the chat input show the lead, effort, context and
  cost above the permission mode, delegation, sandbox and auto reviewer.
  Narrow windows drop the help hint first, then facts from the right of each
  row. Use `/status` for the full details.
- A new chat offers to save a lead and sidekick when either default is
  missing. Each pair shows its destinations and list rates. Fusor asks
  again before adding a destination. Press Esc to decide on a later launch.
  With `TERM` unset, empty or `dumb` Fusor does not ask this, and the chat
  starts with the pair your keys give. On such a terminal a model that cannot
  run stops the launch with one line and exit 2, where it used to draw a
  question.
- The chat and `fusor setup` create `~/.fusor/settings.json` with mode 0600
  and keep the permissions of an existing file. A `lead` or `sidekick` in it
  that is not an object is no longer replaced: nothing is written, and Fusor
  says which of the two is not an object.
- `fusor setup` no longer writes the recommended pair every time. It keeps a
  saved `lead.model` and `sidekick.model` that can run with your keys, exactly
  as they are stored, and writes only a role it changes.
  - It checks a kept model against its provider's model list, and exits 1 if
    the model is retired or not offered to your key, as it does for the
    recommended pair.
  - When a provider could not be reached, its key is not judged: a saved model
    there is kept, and setup says it was not checked.
  - A saved model that cannot run is replaced by the recommended one only when
    that sends code to the same place. Otherwise setup asks first, and the
    answer defaults to No. With `--non-interactive`, or after No, it keeps the
    saved model, says why it cannot run and how to fix it, writes nothing and
    exits 1.
- A hangup during a chat, such as closing the terminal window, now ends the
  chat as SIGTERM does: the terminal is restored and Fusor exits 130. Before,
  the signal killed it. Closing the terminal during a turn no longer ends in
  a panic.
- When an interactive launch finds no provider key, Fusor asks for one with
  hidden input. You can retry a refused key or press Enter to skip it. A
  named lead can now work alone when your keys give no default sidekick.
  Fusor asks only when its input, output and error output are all a terminal.
  With only the error output redirected it exits 2 with one line saying that no
  key was found and that the launch cannot ask. A hangup before the chat starts
  restores the terminal and exits 129. A credentials
  file that cannot be used stops the launch with code 1 before any key is asked for.
- If a model can't run, interactive launch offers alternatives with their
  destinations and list rates. Choose one for this session, enter a missing
  key, or quit. Fusor leaves your saved models unchanged.
- In an ordinary project, Enter chooses **Yes, trust this folder (remembered)**.
  Fusor remembers that one folder and asks again only when its settings gain
  rules, showing just the new rules with no row marked. Instruction files are
  not checked. The row is not offered, with the reason under it, for a folder
  another user owns or anyone can write, for more rules than a record holds,
  or when `~/.fusor/trust.json` cannot be read. If the folder's owner or mode
  changed, or it was forgotten, while the question was up, or the write fails,
  Fusor says `Not remembered: …` and trusts the folder for this session. If
  the project's path leads to another folder by the time you answer Yes, the
  launch stops with exit 3 and `Not started: this folder changed while the
  question was up. Run fusor again.` Use
  `fusor trust --list` to see saved paths and `fusor trust --forget` to remove
  a grant. `fusor trust DIR` still trusts the whole tree, and `/status` names
  such a grant `trust: listed` and a remembered folder `trust: remembered`.
- For a script: `-p` runs in a remembered folder whose rules have not grown,
  and writes nothing. When the settings gained rules it exits 3 with `fusor:
  the settings in PATH gained rules since you trusted it, and -p never asks.
  Run fusor there to review them, or pass --trust for this run.` The text for a
  project that is not trusted changed, and the exit code did not: `fusor: PATH
  is not trusted, and -p never asks. Run fusor trust once, or pass --trust for
  this run, or --no-trust to run without the folder's files.` In the home
  directory, where neither `fusor trust` nor `--trust` works, it names
  `--no-trust` and starting in a project folder instead.
- The other choices are **Yes, for this session only**,
  **No, start without this folder's files** and **Quit**. If the project's
  settings have allow rules or a non-default permission mode, the question
  shows them and marks no row, so Enter alone does not trust the project. The
  mode has a row of its own. Every broad allow rule follows, whatever order the
  project wrote them in and however many there are: each bare tool name such as
  `Bash` or `Write`, then each rule whose pattern has a wildcard, then each path
  rule such as `Edit(src)`, which can name a directory. Up to five exact
  commands come last, and a line counts the other exact commands and names the
  files they are in. A rule cut at 80 characters that holds a wildcard ends in
  `… (+N more, with a wildcard)`. **Yes** accepts all of them, shown or not.
  A question taller than the window asks for a taller window and takes no
  answer.
  A settings file Fusor could not read is named in the question, and no row is
  marked then either. Use `/status` to see how the project is trusted. A wrong `--permission-mode`, and a
  wrong `--model` with `--resume`, still exit 2 before the question. Fusor does not
  ask, and exits 3 as before, when `TERM` is unset, empty or `dumb`, or when error
  output is not a terminal (`fusor 2>file`). The message it prints when a project
  is not trusted now names `--no-trust` as well as `--trust`.
- `fusor config report` explains how a project is trusted. Its JSON
  `trust` field is `listed`, `remembered`, `new rules` or `none`. The
  `trusted` field still tells you whether Fusor read the project's config.
- `fusor trust --list` prints one line for each saved path: the path, whether
  the trust covers everything below it, and `missing`, `new rules` or
  `unreadable` when that applies. `fusor trust --forget [DIR]` removes the
  saved trust for DIR and for the project that holds it (the working directory
  by default), prints one line for each path it removed or did not find, and
  says when a directory above is still trusted. A project that no longer
  exists can be named by its old path, however it is typed. `fusor trust DIR`
  is unchanged.
- `--trust` takes an optional path: `fusor -p PROMPT --trust PATH` runs only
  when PATH is this project or a directory above it, and exits 2 otherwise.
  The grant is still this project's tree, for one run.
- Every change to `~/.fusor/trust.json` now holds `~/.fusor/trust.lock`, so
  two Fusor processes cannot undo each other's changes. A write waits up to
  5 seconds for the lock and then stops with one line. Fusor makes the lock
  file with mode 0600, and refuses one that others can read or write. A Fusor
  build before this one takes no lock: do not change trust with both at once.
- A `~/.fusor` that group or others can write no longer stops every launch.
  It is refused only when it holds a `trust.json` or when Fusor is about to
  write one, as before. With no `trust.json` in it, a launch goes on and says
  one warning line on error output and when the chat opens, naming the
  directory, its mode and `chmod 700`. For a script: `-p` in an untrusted
  project there still exits 3, with the warning and the not-trusted text in
  place of the old refusal.
- Session trust and `--trust` now hold a project to the allow rules and the
  permission mode they accepted, in all three of its settings files:
  `.claude/settings.local.json`, `.fusor/settings.json` and
  `.claude/settings.json`. A new allow rule, or a mode that is not stricter
  than the accepted one, is not applied. A launch that meets one (after the
  question, on `/clear` or `/resume`, or in `-p --trust`) stops with exit 2 and
  says how to review it. During a delegating session the policy rebuild is
  refused: the previous policy stays, Fusor says so once in the chat or on
  stderr, and new delegation waits until the files match again or you restart.
  A removed rule, a rule moved between the three files and a stricter mode
  apply with no question. `fusor trust DIR` still accepts future changes.
- A permission mode the project drops after you accepted it leaves your own
  mode in force. A fresh launch that meets the change says so in one line; on
  `/clear` the session's live mode stays. A mode the project makes stricter
  applies at the next launch, which says so in one line.
- This covers your own `.claude/settings.local.json` too, tracked by git or
  not. If you add an allow rule to it during a session, Fusor refuses it with
  the same message until you start Fusor again and accept it. A model that
  writes that file, after you approve the write, gains nothing by it.
- When `--trust` gave the trust, those messages say to run Fusor without
  `--trust` to review the new rule, since the same command would accept it
  unseen.
- `fusor --no-trust` and `fusor -p PROMPT --no-trust` start a session without the
  folder's files, as the **No** answer does, even in a trusted project. Fusor
  loads none of the project's settings or instruction files and runs no git
  command at launch, and the lead works alone. With `-p`, `--land` is not needed,
  and `fusor.delegation` is `off: this folder's files are not loaded`.
  `--no-trust` cannot be combined with `--trust`. A session started this way can
  be resumed only the same way, and one started with the folder's files only
  with them. See SECURITY.md for what this session does not protect against.
- A session whose journal cannot be read is no longer resumed: Fusor cannot tell
  whether it was started with the folder's files, so `--resume`, `--continue` and
  `/resume` refuse it with one line and exit 2, and the picker says so on its row.
- The session picker counts its height again when the window's width changes, so
  a long explanation under a row no longer pushes other rows out of view. In a
  window too short to show it all, the picker asks for a larger window and takes
  no answer but Esc.
- When `~/.fusor` or its `trust.json` cannot be used, the message now names
  `--no-trust` as well as `--trust`.
- In your home directory, a directory above it or `/`, a bare `fusor` now starts
  a session without the folder's files and says why, on error output and when the
  chat opens. It used to exit 3. `--trust` there is still refused with exit 3.
- In a session without the folder's files, the project's `.fusorignore` can only
  hide more paths. Its lines that start with `!` are not applied, so it cannot
  un-hide what `~/.fusor/fusorignore` hides, and Fusor says so in one line when
  it drops any. A session that loads the project's files reads the two files as
  before.
- In a session without the folder's files that you chose (the **No** answer or
  `--no-trust` in an ordinary project), your own instruction files cannot bring
  the project's files in. A file under `~/.claude` (your `CLAUDE.md`, a rule, or
  anything they import, however deep) that leads to a path inside the project,
  or passes through the project on the way to another file (a link in the
  project that points out of it), is not read, and Fusor names the file that
  asked and the path, on error output and when the chat opens. This is so even
  when your configuration directory is inside the project or links into it. `fusor config report` lists the same skips for a
  project that is not trusted. This does not apply in your home directory, a
  directory above it or `/`: there your own instruction files, their imports and
  their links load as before, so an import of yours that points into a
  repository below your home directory still loads.
- The working directory that Fusor sends with your first message is now escaped:
  `&`, `"`, `<` and `>` in it are written `&amp;`, `&quot;`, `&lt;` and `&gt;`
  (a folder named `R&D` is sent as `R&amp;D`), a control character or a direction
  mark is written `?`, and the line says so when it wrote one of the four. A path
  with none of these is sent as before. The note that a resume from another
  directory adds for the model is escaped the same way and says so too; the chat
  shows the directory names as they are.
- Fusor does not load a project settings file that is larger than 1 MiB or is
  not a regular file, such as a pipe or a device, even in a trusted project.
  `fusor config report` lists the errors. While one of the three project settings
  files is like that, the lead works alone: Fusor says so in one line and
  `/status` gives the reason. A file that turns into a pipe while a delegating
  session runs can still stall that session.
- When a trusted project's settings set `model`, `effortLevel`, `profile.level`,
  `autoCompactEnabled` or `autoCompactWindow` and that value is the one in use,
  Fusor names the setting, its value and the file at launch and on resume, and
  the chat shows the line when it opens. `fusor config report` lists them too, as
  `folder_cost_settings` with `--json`. The chat now also shows the line that
  names a permission mode taken from the project.
- A project's `autoCompactEnabled` that is not true or false, or
  `autoCompactWindow` that is not a positive whole number, is skipped and listed
  by `fusor config report`, so your own setting stays in use.
- With no provider key, `fusor -p` now reports the missing key even when your
  settings name a lead. When the lead you named belongs to a provider, the message
  names that provider's key (for example `OPENAI_API_KEY`); otherwise it names the
  keys that work. If the lead can run but the keys give no default sidekick, the
  message explains how to run with `--no-delegate`. Each case still exits 2. A
  lead that cannot run is now reported before a missing sidekick.
- Outside a git repository or before its first commit, Fusor explains in one
  line how to enable delegation. `/status` shows why delegation is off. Any other
  reason keeps its `delegation off:` line, now printed as one line.
  The `fusor.delegation` field in `-p` JSON keeps its full diagnostic.
- A trusted folder can no longer change where Fusor sends your code. Fusor ignores
  its `lead.model` and `sidekick.model`. Its `model` can select another lead only
  at the same provider and, on OpenRouter, the same upstream vendor. When Fusor
  refuses one of these three settings, it names the setting and file at launch,
  and a launch that cannot start after a refusal names the refused setting too.
  A folder's `model` that does not resolve or has no price is now refused and the
  launch continues with your lead, where it was an error. Fusor also ignores
  `fallbackModel`, `advisorModel`, `modelOverrides` and `env` entries ending in
  `_MODEL` in folder settings.
- A trusted folder's `permissions.defaultMode` can tighten a mode you set in your
  settings, but cannot loosen it; Fusor names the file when it refuses one. `plan`
  and `dontAsk` do not rank against each other, so yours stands. A mode in your
  settings that Fusor cannot read (mistyped, or not text) counts as `default`
  against a folder's. If you set no mode, the folder's mode still applies, and
  when it is `acceptEdits` and in force Fusor says, at launch and on resume, which
  file it comes from. `--permission-mode` still decides the mode over every setting.
- `fusor config report` shows a folder's mode when it is the one in force and
  looser than `default`, and its JSON gains a `folder_mode` field (`null` when
  none). It replaces control characters in the text it prints with `?`, and its
  JSON writes DEL and the C1 controls as `\u` escapes.
- `/model` lets you move the lead to another provider or OpenRouter vendor when you
  have a key and the model has a price. The picker lists every provider with a priced
  model and dims those marked `no key`. Even before the first request, Fusor asks
  before changing destinations and names the recipient. Starting with the next turn,
  the new destination gets the conversation's text, tool calls and results without
  the previous destination's reasoning. `/status` shows where code goes now and
  where it will go after the change.
- A window too small to show where a change would send the conversation cannot
  confirm it: the warning reads `window too small to confirm`, Enter and `c` do
  nothing, and Esc still declines. On a short terminal the warning keeps its
  `Sent to` row on screen.
- The model picker is at most 14 rows tall. A longer list scrolls, and its title
  shows which rows are in view (`1-10 of 11`).
- When you switch upstream vendors at OpenRouter, the new vendor receives the
  conversation's text, tool calls and results without the previous vendor's
  reasoning. Switch back and the first vendor gets its own reasoning again.
- At OpenRouter, switching the lead to a different upstream vendor now takes effect
  at the start of the next turn. Tool calls in the current turn stay with the same
  vendor. A turn starts with your next message, so after an interrupt the change
  applies as soon as you write again. The status line shows the waiting change as
  `(NAME next turn)`, and the warning's estimate for such a change reads
  `about $X at this size; more if this turn adds to it`.
- At OpenRouter, when a new upstream vendor refuses the first request after a switch,
  Fusor goes back to the previous vendor and sends the request again.

## [0.2.0] - 2026-12-16

### Changed

- Once the lead has answered and the conversation reaches 20,000 tokens, `/model` asks
  before switching. It shows the history size, the new model's cache-write rate and
  an estimate of how much re-reading the history could cost. Press `c` to compact it
  on the current model first. If the history is too large, switching requires compaction.
  Enter and `c` answer only after a second with no key pressed, and the answer row says
  `keys active in a moment` until then, so a line typed on or a held Enter confirms
  nothing. Esc and Ctrl+C decline at once.
- `/model` with no name now lists the models at the lead's provider and their list prices.
  At OpenRouter it lists only models from the lead's upstream vendor. Enter switches the
  lead for this session starting with the next request. Esc or Ctrl+C closes the picker,
  and nothing typed while it is open reaches the input. A terminal with fewer than 10 rows
  gets a note instead. `/model save`, `/model sidekick` and `/model A+B` answer
  `not available in this build`. A priced model ID containing `+` still works.
- The `/model` picker lists only the current model of each line, so Fable 5.1 no longer
  appears beside Fable 5.2 unless it is in use or a change to it is waiting.
  `/model claude-fable-5-1` still works.
- The status line now shows model names such as `Opus 5.5`. If Fusor has no name for a
  model, it shows the model ID. `/status` and chat notes keep the full `provider:model` reference.
- `/model NAME` now records the change in the session log and adjusts the compaction
  threshold to the new model's window. If the conversation is too long, Fusor first
  compacts it on the model in use. If it still won't fit, Fusor keeps the current model.
  If the new model refuses its first request as too long, Fusor switches back and retries.
  The change waits for the next request, and until then the status line shows it after the
  model in use as `(NAME next request)`. Typing `/model` with the model in use cancels a
  waiting change.
  Older versions of Fusor cannot read a session log after a model change or a requested compaction.

### Removed

- Intel Macs no longer get a prebuilt binary. The release has builds for macOS on Apple
  silicon, Linux on x86_64 and Linux on arm64. Fusor 0.1.0 was the last version with an Intel
  macOS build, and it stays available. On an Intel Mac, run `npm install -g fusor-code@0.1.0`,
  or run the install script with `FUSOR_VERSION=0.1.0`. To get the latest version, build it
  from source with `cargo install fusor-code --locked`. npm, the install script and Homebrew
  now refuse an Intel Mac with a message that says this.

### Added

- `install.sh` installs the binary from a release with one `curl` command. It checks the
  download against the release's `SHA256SUMS`.

## [0.1.0] - 2026-12-15

The first release. Fusor is a coding agent for the terminal: a lead model plans and decides,
and hands the token-heavy tasks to cheaper sidekick models. It runs on macOS and Linux, as an
interactive chat (`fusor`) and unattended (`fusor -p`). See the [README](README.md).

### Known limits

- This build has no operating-system sandbox. See [Security notes](docs/security-notes.md).
- Only the Anthropic path has run against a live key. The OpenAI and OpenRouter paths are
  covered by tests against hand-written responses from a mock server.
- On a filesystem that cannot swap two files atomically, a landing can overwrite an edit you
  save to the same file at the same moment. See "Landings and your own edits" in the
  security notes.
- A wide table in the lead's answer wraps poorly in a terminal narrower than about 40 columns.

### Chat

- The conversation uses one marker column: a blue `●` leads the lead's prose, `›` your own
  message, and `✓` or `✗` a tool call, which shows its name, its argument and how long it
  took, with its output beneath it. Consecutive successful reads, searches and fetches fold
  into one line such as `Read 3 files, searched 2 patterns`; Ctrl+O shows them one by one. A
  call you were asked about is never folded.
- Chat starts on a clear screen, at the top. What the shell showed moves into scrollback.
- Chat opens with an animated Fusor logo. Set `launchBanner` to `"static"` or `"off"` to skip the animation or hide the logo.
- The launch banner shows the Fusor Code version and the directory where you started chat.
- The spark from the Fusor logo pulses in the chat status line while the lead works.
- Two thin horizontal lines frame the chat input and move with your draft as it grows or shrinks.
  The task panel now sits above the frame. Completion lists, dialogs and landing rows appear inside it.

### Cache tiers

- Each provider's prompt-cache tiers go by the provider's own names: `5m` and `1h` for
  Anthropic, `30m` and `12h` for OpenAI, and `auto` where the provider decides the lifetime.
- `fusor stats` heads each cache-write column with the tier name.
- `fusor stats --json`, and `fusor.model_usage` in `fusor -p --output-format json`, report
  `cache_writes: {"<tier>": tokens}` on every model, provider subtotal and total.
- `providers.<id>.cacheTtl` accepts `short` or `long` for every provider. It also accepts
  `5m` and `1h` for Anthropic, `30m` and `12h` for OpenAI, and all four for OpenRouter.
  It does not accept `auto`.
- Your own `~/.fusor/prices.json` may give write rates as `cache_write: {"<tier>": rate}`.
  The older `cache_write_5m` and `cache_write_1h` keys still load. For a model whose only
  tier is `auto`, `cache_write_5m` is its write rate and `cache_write_1h` is not used.

### Deprecated

- `cache_write_5m` and `cache_write_1h` in `fusor stats --json` and in `fusor.model_usage`.
  They are the sums of the short tiers and of the long tiers, and will be removed in the
  release after the first. Read `cache_writes`.
  For a model whose only tier is `auto`, writes count in `cache_write_5m` even with `long`
  pinned. This includes writes that older logs recorded as `1h`, which builds before the
  first release counted in `cache_write_1h`.

### Times

- With an invalid `TZ` value, rate-limit wait and reset times are shown in UTC.

### For scripts

- In `fusor -p --output-format stream-json`, each event line is the session log record
  itself. Its `usage` carries `cache_writes`, keyed by tier name. The final result line
  keeps `usage.cache_creation.ephemeral_5m_input_tokens` and `ephemeral_1h_input_tokens`,
  which are the short-tier and long-tier sums.
- A session log written by this version is refused by an older build, which reports the
  record as one it cannot parse.
