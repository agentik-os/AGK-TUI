import re, json
M = re.compile(r'\{/\}|\{(accent|muted|faint|ok|warn|err|sel|chip)\}')
def vis(s): return M.sub('', s)
def vl(s): return len(vis(s))
def pad(s, w):
    n = vl(s); assert n <= w, (n, w, vis(s)); return s + ' ' * (w - n)
def two(l, r, w):
    n = vl(l) + vl(r); assert n <= w, (n, w, vis(l), vis(r)); return l + ' ' * (w - n) + r
W = 120; L = 49; P = W - L - 2   # list col, pane col (69)
DIV = '{faint}│{/}'

def header(active, counts, w=W, host='OLED', dim=False):
    names = ['Sessions', 'Projects', 'Library']
    parts = []
    for n in names:
        if n == active and not dim: parts.append('{accent}%s{/}' % n)
        elif n == active: parts.append(n)
        else: parts.append('{muted}%s{/}' % n)
    left = ' agk   ' + '   '.join(parts)
    a, b, c = counts
    right = '{warn}◆ %d needs you{/}   {ok}● %d working{/}   {muted}○ %d idle{/}   {faint}%s{/} ' % (a, b, c, host)
    return two(left, right, w)

G = {'need': '{warn}◆{/}', 'work': '{ok}●{/}', 'idle': '{muted}○{/}', 'int': '{muted}⊘{/}', 'err': '{err}✕{/}'}
GP = {'need': '◆', 'work': '●', 'idle': '○', 'int': '⊘', 'err': '✕'}
S1 = [
 ('work', 'Fix Stripe webhook retries', 'now', 'claude · mbc-api · working 6m'),
 ('need', 'Ship Dusty 1.2 release notes', '2m', 'claude · dusty · asks: allow Bash(git push)?'),
 ('work', 'AGK-TUI input thread rewrite', 'now', 'codex · AGK-TUI · working 14m'),
 ('work', 'Nova episode 4 shot list', 'now', 'hermes · altreality · working 3m'),
 ('idle', 'Sort Agentik and MoonBase inboxes', '41m', 'claude · email · idle'),
 ('work', 'video-ops mirror check', 'now', 'codex · video-ops · working 1m'),
 ('idle', 'Wave 3 checkpoint review', '2h', 'hermes · Agentik-Hub · idle'),
 ('idle', 'unlock-notes', '3h', 'unlock · ~ · idle · local, no cloud'),
 ('int',  'Raycast audio routing', '1d', 'claude · raycast · interrupted · ⏎ resumes'),
]
def rows(sessions, sel, w=L, dim=False, need_bold=True):
    out = []
    for i, (st, title, age, sub) in enumerate(sessions):
        if i == sel:
            a = two(' %s %s' % (GP[st], title), age + ' ', w)
            b = pad('   ' + sub, w)
            out += ['{sel}' + a + '{/}', '{sel}' + b + '{/}']
        else:
            t = '{muted}%s{/}' % title if (dim or st in ('idle', 'int')) else title
            a = two(' %s %s' % (G[st], t), '{faint}%s{/} ' % age, w)
            subc = sub
            if st == 'need':
                k = sub.rfind(' · ')
                subc = '{muted}%s · {/}{warn}%s{/}' % (sub[:k], sub[k+3:])
            else:
                subc = '{faint}%s{/}' % sub if dim else '{muted}%s{/}' % sub
            b = pad('   ' + subc, w)
            out += [a, b]
    return out
def join(left, right, n):
    left = left + [''] * (n - len(left)); right = right + [''] * (n - len(right))
    return [pad(l, L) + DIV + ' ' + pad(r, P) for l, r in zip(left, right)]
def box(lines, w, r=True):
    tl, tr, bl, br = '╭╮╰╯'
    out = [tl + '─' * (w - 2) + tr]
    for l in lines: out.append('│' + pad(l, w - 2) + '│')
    out.append(bl + '─' * (w - 2) + br)
    return out
def hint(chip, items, right='', w=W):
    s = ' ' + chip + '  '
    s += '   '.join('%s {muted}%s{/}' % (k, v) if v else k for k, v in items)
    return two(s, right, w)
LIST = '{muted}LIST{/}'
TYPING = '{chip} TYPING {/}'

screens = []
# ---------- 1 Sessions home
pane1 = [
 two('Ship Dusty 1.2 release notes  {muted}dusty-release · main{/}', '{faint}preview · 69×25{/}', P),
 '',
 '⏺ Update(docs/releases/1.2.md)',
 '  ⎿  Updated with 18 additions and 2 removals',
 '',
 '⏺ Bash(swift build -c release)',
 '  ⎿  Build complete (41.2s)',
 '',
 '⏺ The notes are written and the release build passes. Next I will',
 '  push the tag so dusty-releases picks it up.',
 '',
 '⏺ Bash(git push origin main --tags)',
 '',
] + box([
 ' Bash command',
 '',
 '   git push origin main --tags',
 '   Push the release notes and the v1.2.0 tag',
 '',
 ' Do you want to proceed?',
 ' ❯ 1. Yes',
 "   2. Yes, and don't ask again for git push commands in dusty",
 '   3. No, and tell Claude what to do differently (esc)',
], P)
left1 = rows(S1, 1) + ['', '', '', '', '', ' {faint}14 archived   A{/}']
body1 = join(left1, pane1, 26)
s1 = [header('Sessions', (1, 4, 3)), ''] + body1 + ['',
 hint(LIST, [('⏎', 'type'), ('space', 'next ◆'), ('n', 'new'), ('r', 'title'), ('a', 'auto-title'), ('x', 'close'), ('/', 'filter'), ('ctrl-p', 'commands'), ('?', 'keys')])]
screens.append(('1 Sessions home', s1))

# ---------- 2 Typing
S2 = list(S1); S2[0] = ('idle', 'Fix Stripe webhook retries', 'now', 'claude · mbc-api · your turn')
pane2 = [
 two('Fix Stripe webhook retries  {muted}mbc-stripe · fix/retries{/}', '{ok}live{/} {faint}· 69×25{/}', P),
 '',
 '⏺ Read(apps/api/src/billing/webhooks.ts)',
 '  ⎿  Read 214 lines',
 '',
 '⏺ The handler returns 500 when Stripe retries an event that was',
 '  already processed, so Stripe keeps retrying for three days. I will',
 '  make it idempotent on event.id and return 200 for duplicates.',
 '',
 '⏺ Update(apps/api/src/billing/webhooks.ts)',
 '  ⎿  Updated with 14 additions and 3 removals',
 '',
 '⏺ Bash(bun test billing)',
 '  ⎿  48 pass · 0 fail (2.1s)',
 '',
 '⏺ All 48 tests pass. Duplicate events now return 200 and are logged',
 '  once. Want me to open the PR?',
 '',
 '',
 '',
 '',
] + box([' > yes, open the PR against main and link MOO-2031▌'], P) + ['  ? for shortcuts', '']
left2 = rows(S2, 0, dim=True) + ['', '', '', '', '', ' {faint}14 archived{/}']
body2 = join(left2, pane2, 26)
s2 = [header('Sessions', (1, 3, 4), dim=True).replace(' agk   Sessions', ' agk   {muted}Sessions{/}'), ''] + body2 + ['',
 hint(TYPING, [('', ''), ], ) ]
s2[-1] = two(' ' + TYPING + '  {muted}keys go to claude{/}   ctrl-g {muted}back to list{/}   shift-⏎ {muted}newline{/}   pgup {muted}history{/}   drag {muted}copy{/}   paste {muted}arrives whole{/}', '', W)
screens.append(('2 Typing into a session', s2))

def overlay(base, ov, top, w):
    out = []
    left = (W - w) // 2
    for i, r in enumerate(base):
        plain = vis(r).ljust(W)
        if top <= i < top + len(ov):
            o = ov[i - top]
            a = plain[:left]; b = plain[left + w:]
            out.append(('{faint}%s{/}' % a if a.strip() else a) + o + ('{faint}%s{/}' % b.rstrip() if b.strip() else ''))
        else:
            out.append('{faint}%s{/}' % plain.rstrip() if plain.strip() else '')
    return out

# ---------- 3 Launcher
OW = 66
def arow(k, name, status, sel=False, role='muted'):
    inner = two('    %s   %s' % (k, name), status + '   ', OW - 2)
    if sel: return '{sel}' + inner + '{/}'
    return two('    {muted}%s{/}   %s' % (k, name), '{%s}%s{/}   ' % (role, status), OW - 2)
lau = box([
 '',
 '   New session',
 '',
 '   {accent}Agent{/}',
 arow('h', 'Hermes', 'ready'),
 arow('x', 'Codex', 'ready'),
 arow('c', 'Claude', 'ready · last used', sel=True),
 arow('o', 'OpenCode', 'not installed', role='faint'),
 arow('r', 'OpenRouter', 'setup required', role='warn'),
 arow('t', 'Terminal', 'login shell'),
 arow('u', 'Unlock Agent', 'local Qwen · no cloud'),
 '',
 two('   {muted}Folder{/}   ~/Projects/dusty', '{faint}main · 1 live here{/}   ', OW - 2),
 two('   {muted}Name{/}     dusty-2', '{faint}a-z 0-9 - · 3 to 80{/}   ', OW - 2),
 '   {muted}Prompt{/}   {faint}optional · sent once the pane is live{/}',
 '',
], OW)
base3 = [vis(r) for r in s1]
base3[-1] = ''
s3 = overlay(s1[:-1] + [''], lau, 5, OW)
s3[-1] = hint(LIST, [('↑↓', 'or letter picks agent'), ('⏎', 'next, then create and open'), ('tab', 'field'), ('esc', 'cancel')], right='{faint}n ⏎ ⏎ repeats the last agent{/} ')
screens.append(('3 New-session launcher', s3))

# ---------- 4 Palette
PW = 78
def prow(label, key='', sel=False, pre='    '):
    if sel: return '{sel}' + two(pre + label, key + '   ', PW - 2) + '{/}'
    return two(pre + label, '{faint}%s{/}   ' % key, PW - 2)
pal = box([
 '',
 '   {accent}›{/} ▌{faint}Search sessions, actions, projects, library, settings{/}',
 '',
 '   {muted}Needs you{/}',
 '{sel}' + two('   ◆ Ship Dusty 1.2 release notes   asks: allow Bash(git push)?', '2m   ', PW - 2) + '{/}',
 '',
 '   {muted}This session · Ship Dusty 1.2 release notes{/}',
 prow('Set title…', 'r'),
 prow('Auto-title with the local model', 'a'),
 prow('Rename session id…', 'R'),
 prow('Close and archive…', 'x'),
 prow('Copy session id'),
 '',
 '   {muted}Create{/}',
 prow('New session…', 'n'),
 prow('New Claude session in dusty'),
 '',
 '   {muted}Go to{/}',
 prow('Projects', '2'),
 prow('Library', '3'),
 prow('Archive · 14 sessions', 'A'),
 prow('Settings', ','),
 '',
], PW)
s4 = overlay(s1[:-1] + [''], pal, 2, PW)
s4[-1] = hint(LIST, [('↑↓', 'move'), ('⏎', 'run'), ('esc', 'close')], right='{faint}searches 9 sessions · 13 projects · 141 library items · settings{/} ')
screens.append(('4 Command palette', s4))

# ---------- 5 Library
def mrow(st, name, src, status, sel=False, role='muted'):
    if sel:
        return '{sel}' + pad(' %s %-18s %-7s %s' % (GP[st], name, src, status), L) + '{/}'
    return pad(' %s %-18s {faint}%-7s{/} {%s}%s{/}' % (G[st], name, src, role, status), L)
mcp = [
 mrow('err', 'dashlane', 'C', 'connection closed', sel=True),
 mrow('err', 'comfy-cloud', 'C', 'needs sign-in', role='err'),
 mrow('work', 'linear', 'C X H', 'connected'),
 mrow('work', 'composio', 'C X H', 'connected'),
 mrow('work', 'obsidian', 'C H', 'connected'),
 mrow('work', 'kinocut', 'C', 'connected'),
 mrow('work', 'tailscale', 'C', 'connected'),
 mrow('work', 'termius', 'C', 'connected'),
 mrow('work', 'comfyui', 'C H', 'connected'),
 mrow('work', 'elevenlabs', 'C H', 'connected'),
 mrow('work', 'orbstack', 'C X', 'connected'),
 mrow('work', 'chrome-devtools', 'C X', 'connected'),
 mrow('idle', 'ableton', 'C', 'not checked', role='faint'),
 mrow('idle', 'logic-pro', 'C', 'not checked', role='faint'),
 mrow('idle', 'final-cut-pro', 'C', 'not checked', role='faint'),
 mrow('idle', 'davinci-resolve', 'C', 'not checked', role='faint'),
 mrow('idle', 'pixelmator', 'C', 'not checked', role='faint'),
 mrow('idle', 'stream-deck', 'C', 'not checked', role='faint'),
 mrow('idle', 'vexa', 'H', 'not checked', role='faint'),
 mrow('idle', 'ollama', 'X H', 'not checked', role='faint'),
 '',
 ' {faint}12 more   C Claude · X Codex · H Hermes{/}',
]
det = [
 two('dashlane   {muted}MCP server · stdio{/}', '{err}✕ connection closed{/}', P),
 '',
 '{muted}Status{/}      Connection closed',
 '            {muted}reported 4m ago by{/} Fix Stripe webhook retries',
 '{muted}Used by{/}     Claude',
 '{muted}Config{/}      ~/.claude.json → mcpServers.dashlane',
 '{muted}Command{/}     npx … {faint}‹arguments redacted›{/}',
 '',
 '{muted}AGK does not probe servers. Status is the last result an agent{/}',
 '{muted}session reported; "not checked" means no session has tried yet.{/}',
 '',
 '',
 '{faint}In the other sections{/}',
 '{muted}Agents, OS{/}  ⏎ {muted}conversations ·{/} n {muted}new ·{/} x {muted}close runtime ·{/} esc {muted}back{/}',
 '{muted}Skills{/}      {muted}one row per skill, sources merged, description and path{/}',
 '{muted}Rules{/}       {muted}full text and scope, read-only{/}',
]
sect = ' {muted}Agents 1   OS 0{/}   MCP 32   {muted}Skills 104   Rules 4{/}'
body5 = join(mcp, det, 24)
s5 = [header('Library', (1, 4, 3)), '', pad(sect, W).rstrip(), ''] + body5 + ['',
 hint(LIST, [('tab', 'section'), ('↑↓', 'move'), ('/', 'filter'), ('y', 'copy name'), ('f5', 'rescan'), ('ctrl-p', 'commands')], right='{faint}library read 2m ago{/} ')]
screens.append(('5 Library', s5))

# ---------- 6 Settings
SW = 92
def srow(label, vals, cur, focus=False):
    out = []
    for i, v in enumerate(vals):
        if i == cur and focus: out.append('{chip} %s {/}' % v)
        elif i == cur: out.append(' %s ' % v)
        else: out.append('{muted} %s {/}' % v)
    return '     %s%s' % (('%-17s' % label) if focus else '{muted}%-17s{/}' % label, ' '.join(out))
st = box([
 '',
 two('   Settings', '{faint}saved to ~/.config/agk/tui.conf{/}   ', SW - 2),
 '',
 '   {muted}Appearance{/}',
 srow('Theme', ['Auto', 'Dark', 'Light', 'Custom…'], 0, focus=True),
 '     {faint}                 follows the terminal background · 13 older themes stay in ctrl-p{/}',
 srow('Rows', ['Two lines', 'One line'], 0),
 srow('Colour depth', ['Auto', '24-bit', '256', '16'], 0),
 '',
 '   {muted}Sessions{/}',
 srow('List order', ['Fixed', 'By activity'], 0),
 srow('Preview', ['Beside the list', 'Off'], 0),
 srow('While typing', ['Keep the list', 'Hide the list'], 0),
 srow('Resize session', ['Only while I type', 'Never'], 0),
 srow('Alert on ◆', ['Off', 'Bell', 'Notification'], 0),
 '',
 '   {muted}Agents{/}',
 '     Hermes {ok}ready{/}      Codex {ok}ready{/}      Claude {ok}ready{/}      Terminal {ok}ready{/}',
 '     Unlock Agent {ok}ready{/}   OpenRouter {warn}setup required{/}   OpenCode {faint}not installed{/}   {faint}⏎ sets up{/}',
 '',
 '   {muted}Health{/}',
 '     {muted}Data{/} 1s old   {muted}RMUX{/} linked   {muted}key to pane{/} 9 ms   {muted}frame{/} 4 ms   {muted}dropped keys{/} 0',
 '     {muted}Host{/} CPU 44%   RAM 79%   disk 24%   {faint}read only while this page is open{/}',
 '     {faint}agk-tui 2.0 · sessions keep running when AGK quits{/}',
], SW)
s6 = overlay(s1[:-1] + [''], st, 2, SW)
s6[-1] = hint(LIST, [('↑↓', 'row'), ('←→', 'change, live preview'), ('⏎', 'save'), ('esc', 'revert and close'), ('E', 'edit custom colours')])
screens.append(('6 Settings', s6))

# ---------- 7 Compact
CW = 48
def crow(sessions, sel):
    out = []
    for i, (st, title, age, sub) in enumerate(sessions):
        if i == sel:
            out += ['{sel}' + two(' %s %s' % (GP[st], title), age + ' ', CW) + '{/}', '{sel}' + pad('   ' + sub, CW) + '{/}']
        else:
            t = '{muted}%s{/}' % title if st in ('idle', 'int') else title
            out += [two(' %s %s' % (G[st], t), '{faint}%s{/} ' % age, CW), pad('   {muted}%s{/}' % sub, CW)]
    return out
S7 = [(a, b, c, d.replace(' · local, no cloud', '').replace(' · ⏎ resumes', '')) for a, b, c, d in S1]
s7 = [two(' agk   {accent}Sessions{/} {faint}›{/}', '{warn}◆ 1{/}  {ok}● 4{/}  {muted}○ 3{/} ', CW), ''] + crow(S7, 1) + ['', '', '', '',
 ' {faint}14 archived   A{/}', '',
 two(' ' + LIST + '  ⏎ {muted}type{/}  space {muted}next ◆{/}  n {muted}new{/}', '{warn}data 3s{/} ', CW)]
screens.append(('7 Compact phone layout', s7))

out = {}
for name, rs in screens:
    rs = [r if r.endswith('{/}') else r.rstrip() for r in rs]
    mx = max(vl(r) for r in rs)
    print('=====', name, len(rs), 'rows, max', mx)
    for r in rs: print(vis(r))
    assert mx <= 120 and 26 <= len(rs) <= 34, (name, mx, len(rs))
    # marker balance, no nesting
    for r in rs:
        depth = 0
        for m in M.finditer(r):
            if m.group(0) == '{/}': depth -= 1
            else: depth += 1
            assert 0 <= depth <= 1, r
        assert depth == 0, r
    out[name] = rs
json.dump(out, open('screens.json', 'w'), ensure_ascii=False, indent=1)
