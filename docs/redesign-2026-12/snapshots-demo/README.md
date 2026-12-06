# Live run on the installed build (2026-12-06)

The binary is the one installed on OLED (`~/.local/lib/agk-terminal/bin/agk-tui`, built from a4d46ca). It runs in a throwaway RMUX server with its own `HOME` and `RMUX_TMPDIR`, next to three demo shell sessions. Keys and SGR mouse events are sent with `rmux send-keys`, and after each step the screen is read back with `capture-pane`. Each file holds the screen after one step. The last line of every file is the mode chip (LIST or TYPING) and its key hints.

| Step | What is sent | Expected | 160x45 | 48x27 |
|---|---|---|---|---|
| 01–02 | start, ↓ | list, selection moves | ✓ | ✓ |
| 03–05 | ⏎, text, ⏎ | typing in the session; the command runs once | ✓ | ✓ |
| 06 | Tab | list, the session stays displayed | ✓ | ✓ |
| 07–09 | ↓ to AGK's own row, Tab, ↓ | entry refused with a reason; arrows still move | ✓ | ✓ |
| 10–12 | Tab, Tab Tab, Tab | typing, zoom full width, back to list | ✓ | ✓ |
| 13–14 | Tab, Ctrl-g | typing, back to list | ✓ | ✓ |
| 16 | click on a row while typing | the selected row leaves typing; another row switches the typed session | ✓ | ✓ |
| 18 | click on empty list space | leaves typing | ✓ | ✓ |
| 20 | wheel over the list | leaves typing | ✓ | ✓ |
| 21–24 | Ctrl-p, Esc, ?, Esc | palette and key sheet open and close | ✓ | ✓ |

In compact mode (48x27), the list stays visible while you type.

Full gate run in a Terminal window on the same day: `scripts/test.sh` passed with code 0. The results were 279 Rust unit tests and 45 integration tests passed, fmt and clippy clean, 245 Python tests passed with 1 skipped, and 15 hermes-fleet tests passed.

That window also showed two Python failures that the agent shell had hidden; both are fixed in this commit:

- **HOOKS.md:** the Hermes snippet used `~/...`, which Hermes does not expand. It now uses an absolute path with a `YOU` placeholder.
- **test_macos_bootstrap:** the test put its AF_UNIX socket under the default macOS `TMPDIR`, which made the path longer than 104 bytes. The socket now lives in `/tmp`.
