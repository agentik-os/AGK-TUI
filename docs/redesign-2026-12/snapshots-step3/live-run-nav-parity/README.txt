Navigation parity click-through, 6 Dec 2026 (NAV-PARITY-DIAGNOSIS.md, STEP1-SPEC §4.1).
Release build target/release/agk-tui (not installed), throwaway rmux 0.10 server with its own
HOME and RMUX_TMPDIR, AGK_ENVIRONMENT=agentik, tui.conf theme=midnight. AGK in zz-agk at 160x45;
plain rmux sessions term-bar (less), term-baz and term-foo (zsh). Keys with send-keys, mouse with
SGR sequences, screens with capture-pane. Sessions removed one by one; the server exited by itself.
Local paths in the captures are shortened to ~ (columns padded).

01 start                       frame: hairlines rows 1/43 with ┬ ┴, line at col 52, pane at col 55, 104x40
02 Enter on less               typing; no "pgup history" (full-screen program)
03 Tab                         list focus, terminal view kept, pane "live", LIST hints
04 Down                        term-baz previewed live
05 Enter                       types into term-baz; window sized 104x40
06 Tab, Down, Tab              types into term-foo
07 Tab Tab (double)            zoom: list hidden, 158x40 (width - 2), tui.conf untouched
08 Tab                         list back, list focus
09 Ctrl-g from the list focus  LIST
10 Ctrl-g from the pane        LIST
11 click on the selected row   list focus
12 click on empty list space   list focus
13 click on another row        typing switches to it
14 wheel over the list         list focus, selection moved by 3
15 click a row (list focus)    selects, live preview
16 second click                types into it
17 pane click (list focus)     types into the selected session
18 Enter on AGK's own row      refused, status says why, focus stays on the list
19 Up                          selection moves again
20 LIST Tab on AGK's own row   refused, focus back on the list
21 Up                          selection moves again
22-23 pane click on own row    refused; Up moves the selection
24-28 r, q, Right, n, x        from the list focus: title prompt, quit confirm, Projects, launcher, close confirm
30 Up while typing             shell history (arrows go to the program)
31 resize to 120x30            typed session follows: 67x25
32 z, Enter                    hidden-list typing 118x25 (width - 2); theme=midnight kept
33 Tab with z                  list shown with the focus
34-35 48x27 typing, Tab        compact: Tab returns to LIST
