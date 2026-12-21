# Regenerate the startup picture

After updating the workspace version and lockfile, run this from the repository
root on macOS or Linux with the project's Rust toolchain, Git, tmux and Python
3.10 or later. Python uses only the standard library.

```sh
python3 -B docs/assets/startup-picture/capture.py
```

`capture.py` builds the debug test rig and runs a copy outside Cargo's build
tree in a private 80×36 tmux pane. It creates a disposable Git project and
fresh home directories, sets both models, disables updates and uses a scripted
provider with a generated fake key. All three provider URLs point to a
non-listening loopback port. The temporary files and tmux server are removed
after capture.

`render.py` replaces the temporary path with `/Users/you/src/app`, rewraps the
trust message and trims blank rows to keep the input fixed in the 80×28 picture.
It preserves the 11.3-second loop and shows the final frame for reduced motion.

Review [the SVG](../fusor-startup.svg) and the final rows printed by the command.
Run `cargo test --locked -p fusor-tui --lib banner` to compare the wordmark,
version, launch lines and status rows with the TUI.
