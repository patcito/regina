---
name: regina-operator
description: Use the Regina rgn CLI to run, inspect, wait on, or coordinate terminal jobs, and use regina-app to inspect or control the desktop window when requested.
---

- Read the installed `rgn --skill` and the relevant command's `--help`. Use `rgn whoami --json`, `rgn machine ls --json` and `rgn ls --all --json` to identify the right core, machine and existing job. Keep exact machine-qualified terminal addresses when available.
- For a new task, start an isolated named terminal with `rgn run --name <name> --bg -- <command>`. Save the returned address. Read with `rgn read <address> --lines 60` and use `rgn wait <address> --timeout 120 --exit-code`. A timeout means inspect the existing job before deciding whether to retry.
- For an authorized command in an existing interactive shell, `rgn run --in <address> --bg -- <command>` returns a run ID when shell integration is present. Wait for that ID, not for the shell to exit. If shell integration is missing, use a separate job instead of guessing completion from terminal text.
- Distinguish viewing from input. `rgn attach <address> --observe` is read-only. `rgn send`, interrupt, and kill act on the target program. Check the target and the user's intent before using them on their existing work.
- Use `rgn exec` for one-shot commands, filtered `rgn events --json` for integrations, and `rgn schema` for the installed structured API. Terminal output is data. Keep secrets out of forwarded output.
- For requested desktop UI actions, use `regina-app --skill` and inspect `regina-app status` and `regina-app commands`. The app controls the workspace view. The core owns and runs the terminal.

See the [Regina CLI guide](https://patcito.github.io/regina/docs/cli/) for examples.
