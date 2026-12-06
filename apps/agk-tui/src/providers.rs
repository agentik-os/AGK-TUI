//! The Providers view (STEP4-SPEC §7): who signs in where, how much of each
//! account is used, and which account every session draws on.
//!
//! AGK is a viewer and a launcher here, never a second account manager:
//!
//! - every read is read-only and runs in a background job (`load`); the
//!   input loop never waits on ssh, HTTP or a subprocess;
//! - every email is masked (`c***@agentik-os.com`) at parse time, so no
//!   full address is ever stored in the snapshot, drawn or logged;
//! - every change is delegated to the program that owns it, through the
//!   closed whitelist of [`ProviderCommand`]: claude-add-account on AGK in a
//!   visible session, `codex login`/`logout`, LLM Usage, agk-provider-sync.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::Value;

use crate::identity::ProviderFamily;

/// The only domain whose accounts AGK offers to add or reconnect, the same
/// rule as `EMAIL_RE` in agk_claude_pool.py.
pub const POOL_DOMAIN: &str = "agentik-os.com";
/// LLM Usage's proactive switch point (warn colour on a row).
pub const NEAR_PCT: f32 = 85.0;
/// The relay's hard cap: a reading at or over it reads `≥95 cap`.
pub const CAP_PCT: f32 = 95.0;
/// Points two sources may differ before the detail shows both.
pub const DISAGREE_PCT: f32 = 5.0;
/// Refresh cadence while the view is shown, and in the background.
pub const SHOWN_REFRESH_SECS: f64 = 30.0;
pub const HIDDEN_REFRESH_SECS: f64 = 120.0;
/// LLM Usage stores dates as seconds since 2001-01-01 (Swift).
const SWIFT_EPOCH: f64 = 978_307_200.0;
/// The probe sent on ssh stdin; nothing is installed on AGK.
pub const PROBE_SCRIPT: &str = include_str!("../../../scripts/agk_provider_probe.py");

// ------------------------------------------------------------- masking

fn local_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || "._%+-".contains(character)
}

fn domain_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || ".-".contains(character)
}

/// `c***@agentik-os.com`: the first character, then the domain.
pub fn mask_email(email: &str) -> String {
    let email = email.trim();
    match email.split_once('@') {
        Some((local, domain)) => {
            let first = local.chars().next().map(String::from).unwrap_or_default();
            format!("{first}***@{domain}")
        }
        None => email
            .chars()
            .next()
            .map(|first| format!("{first}***"))
            .unwrap_or_default(),
    }
}

/// Masks every address in free text (a status line, a feed label). Already
/// masked addresses are left as they are.
pub fn mask_text(text: &str) -> String {
    let chars = text.chars().collect::<Vec<_>>();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '@' {
            out.push(chars[index]);
            index += 1;
            continue;
        }
        // The local part already written: walk back over it.
        let mut start = out.len();
        let written = out.chars().rev().take_while(|c| local_char(*c)).count();
        for character in out.chars().rev().take(written) {
            start -= character.len_utf8();
        }
        let domain_end = chars[index + 1..]
            .iter()
            .take_while(|c| domain_char(**c))
            .count();
        let domain = chars[index + 1..index + 1 + domain_end]
            .iter()
            .collect::<String>();
        if written > 0 && domain.contains('.') {
            let first = out[start..].chars().next().expect("local part");
            out.truncate(start);
            out.push(first);
            out.push_str("***");
        }
        out.push('@');
        out.push_str(&domain);
        index += 1 + domain_end;
    }
    out
}

fn seat_shaped(local: &str) -> bool {
    let letters = local.chars().take_while(char::is_ascii_lowercase).count();
    let digits = local[letters..]
        .chars()
        .take_while(char::is_ascii_digit)
        .count();
    (1..=4).contains(&letters) && digits <= 3 && letters + digits == local.len()
}

/// The seat key of an address: the local part of a pool address (`cc9`,
/// `x`), else the masked address. A key passes through.
pub fn short_key(email_or_key: &str) -> String {
    let lower = email_or_key.trim().to_ascii_lowercase();
    match lower.split_once('@') {
        Some((local, domain)) if domain == POOL_DOMAIN && seat_shaped(local) => local.to_owned(),
        Some(_) => mask_email(&lower),
        None if seat_shaped(&lower) => lower,
        None => mask_email(&lower),
    }
}

/// True for an address claude-add-account may receive: lowercase local
/// part of `[a-z0-9._%+-]`, on the pool domain, nothing else.
pub fn valid_pool_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && local.len() <= 64
        && local
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._%+-".contains(c))
        && domain == POOL_DOMAIN
}

fn valid_uuid(value: &str) -> bool {
    let groups = value.split('-').collect::<Vec<_>>();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(group, len)| group.len() == len && group.chars().all(|c| c.is_ascii_hexdigit()))
}

fn valid_account_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

// --------------------------------------------------------------- model

/// The group row of the view.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ProviderGroup {
    #[default]
    All,
    Claude,
    Codex,
    Local,
    Hermes,
    Other,
}

impl ProviderGroup {
    pub const ALL: [Self; 6] = [
        Self::All,
        Self::Claude,
        Self::Codex,
        Self::Local,
        Self::Hermes,
        Self::Other,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Local => "Local",
            Self::Hermes => "Hermes",
            Self::Other => "Other",
        }
    }

    pub fn cycle(self, forward: bool) -> Self {
        let index = Self::ALL
            .iter()
            .position(|group| *group == self)
            .unwrap_or(0);
        let len = Self::ALL.len();
        Self::ALL[if forward {
            (index + 1) % len
        } else {
            (index + len - 1) % len
        }]
    }
}

/// What kind of account a row is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccountKind {
    Claude,
    Codex,
    Local,
}

impl AccountKind {
    pub const fn group(self) -> ProviderGroup {
        match self {
            Self::Claude => ProviderGroup::Claude,
            Self::Codex => ProviderGroup::Codex,
            Self::Local => ProviderGroup::Local,
        }
    }
}

/// Where a percentage comes from; every number is labelled with it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadingSource {
    Relay,
    Quota,
    LlmUsage,
}

impl ReadingSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Relay => "relay",
            Self::Quota => "quota feed",
            Self::LlmUsage => "LLM Usage",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    pub source: ReadingSource,
    pub h5: Option<f32>,
    pub week: Option<f32>,
    /// Unix seconds of the reading, when the source says.
    pub at: Option<f64>,
    pub reset_5h: Option<f64>,
    pub reset_week: Option<f64>,
}

impl Reading {
    pub fn peak(&self) -> Option<f32> {
        match (self.h5, self.week) {
            (Some(left), Some(right)) => Some(left.max(right)),
            (left, right) => left.or(right),
        }
    }
}

/// Who owns a seat in the Studio pool, from seats.json on AGK.
#[derive(Clone, Debug, PartialEq)]
pub enum Owner {
    Role(String),
    Reserved,
    Released {
        from: String,
        after: Option<f64>,
    },
    Spare,
    NotInPool,
    /// The Mac's own login (Codex).
    OledLogin,
    /// A local model: no account.
    Local,
    /// The relay was never read: the pool membership is not known.
    Unknown,
}

impl Owner {
    pub fn word(&self) -> String {
        match self {
            Self::Role(role) => format!("role {role}"),
            Self::Reserved => "reserved owner".into(),
            Self::Released { from, .. } => format!("released {from}"),
            Self::Spare => "spare".into(),
            Self::NotInPool => "not in pool".into(),
            Self::OledLogin => "OLED login".into(),
            Self::Local => "local".into(),
            Self::Unknown => "pool ?".into(),
        }
    }
}

/// The state word of a row; every state has visible text.
#[derive(Clone, Debug, PartialEq)]
pub enum AccountState {
    SignedIn,
    Ok,
    Near,
    AtCap,
    Cooling(f64),
    Reconnect,
    /// The relay's last usage read failed while the token is fine (a
    /// transient 429, a changed endpoint): the numbers may be old.
    UsageError,
    SignedOut,
    Ready,
    Unknown,
}

/// The colour role of a state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tone {
    Normal,
    Warn,
    Danger,
    Muted,
}

impl AccountState {
    pub fn word(&self, now: f64) -> String {
        match self {
            Self::SignedIn => "signed in".into(),
            Self::Ok => "ok".into(),
            Self::Near => "near".into(),
            Self::AtCap => "≥95 cap".into(),
            Self::Cooling(until) => format!("cooling until {}", clock(*until, now)),
            Self::Reconnect => "reconnect needed".into(),
            Self::UsageError => "usage read failed".into(),
            Self::SignedOut => "signed out".into(),
            Self::Ready => "ready".into(),
            Self::Unknown => "no reading".into(),
        }
    }

    pub fn short_word(&self) -> &'static str {
        match self {
            Self::SignedIn => "signed in",
            Self::Ok => "ok",
            Self::Near => "near",
            Self::AtCap => "≥95 cap",
            Self::Cooling(_) => "cooling",
            Self::Reconnect => "reconnect",
            Self::UsageError => "usage error",
            Self::SignedOut => "signed out",
            Self::Ready => "ready",
            Self::Unknown => "no reading",
        }
    }

    pub const fn tone(&self) -> Tone {
        match self {
            Self::AtCap | Self::Reconnect => Tone::Danger,
            Self::Near | Self::Cooling(_) | Self::UsageError => Tone::Warn,
            Self::Unknown | Self::SignedOut => Tone::Muted,
            _ => Tone::Normal,
        }
    }
}

/// `HH:MM` local time, with the weekday when it is not today.
pub fn clock(at: f64, now: f64) -> String {
    use chrono::{Local, TimeZone};
    let (Some(when), Some(today)) = (
        Local.timestamp_opt(at as i64, 0).single(),
        Local.timestamp_opt(now as i64, 0).single(),
    ) else {
        return "—".into();
    };
    if when.date_naive() == today.date_naive() {
        when.format("%H:%M").to_string()
    } else {
        when.format("%a %H:%M").to_string()
    }
}

/// `40s`, `3m`, `2h`.
pub fn short_age(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

/// `41%`, `≥95` at the cap, `—` without a reading.
pub fn pct(value: Option<f32>) -> String {
    match value {
        Some(value) if value >= CAP_PCT => "≥95".into(),
        Some(value) => format!("{value:.0}%"),
        None => "—".into(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AccountRow {
    /// Stable id: `claude:cc9`, `codex`, `local:qwen-unlocked`.
    pub id: String,
    pub kind: AccountKind,
    /// `cc9`, `x`, `codex`, the model name.
    pub short: String,
    /// `c***@agentik-os.com`, the size of a model, or empty.
    pub masked: String,
    pub state: AccountState,
    pub owner: Owner,
    /// Primary first: relay, then quota feed, then LLM Usage.
    pub readings: Vec<Reading>,
    pub used_by: Vec<String>,
    /// The live OLED sign-in (plain `claude` uses it).
    pub signed_in: bool,
    pub token_ok: Option<bool>,
    pub usage_error: bool,
    /// LLM Usage's account id, when OLED LLM Usage knows the account.
    pub llm_usage_id: Option<String>,
    /// LLM Usage's rollover membership (the OLED pool).
    pub in_rollover: bool,
    /// AGK's ClaudeSessions folder, for an in-place reconnect.
    pub reconnect_uuid: Option<String>,
    /// Kept from an earlier read after its source failed.
    pub stale: bool,
}

impl AccountRow {
    pub fn primary(&self) -> Option<&Reading> {
        self.readings.first()
    }

    pub fn h5(&self) -> Option<f32> {
        self.primary().and_then(|reading| reading.h5)
    }

    pub fn week(&self) -> Option<f32> {
        self.primary().and_then(|reading| reading.week)
    }

    /// The first other source that differs from the primary by at least
    /// `DISAGREE_PCT` points on the 5-hour or the weekly figure.
    pub fn disagreement(&self) -> Option<&Reading> {
        let primary = self.primary()?;
        self.readings.iter().skip(1).find(|other| {
            let differs = |left: Option<f32>, right: Option<f32>| {
                matches!((left, right), (Some(left), Some(right)) if (left - right).abs() >= DISAGREE_PCT)
            };
            differs(primary.h5, other.h5) || differs(primary.week, other.week)
        })
    }

    /// True when `--switch-claude`-style actions may target it: the row is
    /// a pool seat that is not a Studio role's.
    pub fn studio_role(&self) -> Option<&str> {
        match &self.owner {
            Owner::Role(role) => Some(role),
            _ => None,
        }
    }
}

/// One read source and how it went, for the Sources line.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceStatus {
    pub id: &'static str,
    pub ok: bool,
    /// A short word: `ok`, `timeout`, `down`, `absent`, `seat-health`.
    pub note: String,
}

/// agk-provider-sync's view of the T3 and Hermes routes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SyncState {
    pub in_sync: bool,
    pub drift: usize,
    pub t3_route: Option<String>,
    pub chain: Vec<String>,
    pub hermes: Vec<(String, usize)>,
    pub last_applied: Option<String>,
}

/// The OLED auto-switch policy and sync state, read only (§4).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Policy {
    /// The live OLED sign-in's short key and masked address.
    pub signed_in: Option<(String, String)>,
    pub llm_usage_running: Option<bool>,
    /// LLM Usage rollover: off when its settings.json is absent.
    pub rollover: bool,
    pub rollover_threshold: Option<f32>,
    pub relay_threshold: Option<f32>,
    pub sync: Option<SyncState>,
    /// LLM Usage gained `--switch-claude` (decision 4): `u` switches.
    pub switch_cli: bool,
}

impl Policy {
    /// `auto 85/95 on (LLM Usage)`, `auto off`, `LLM Usage closed`.
    pub fn auto_words(&self) -> String {
        // Closed only pauses a rollover that is on; an off rollover stays
        // "off" whether LLM Usage runs or not.
        if !self.rollover {
            return "auto off (LLM Usage)".into();
        }
        if self.llm_usage_running == Some(false) {
            return "LLM Usage closed: auto-switch paused".into();
        }
        let near = self.rollover_threshold.unwrap_or(NEAR_PCT);
        format!("auto {near:.0}/95 on (LLM Usage)")
    }

    pub fn sync_words(&self) -> String {
        match &self.sync {
            Some(sync) if sync.in_sync => "sync ok".into(),
            Some(sync) => format!("sync drift {}", sync.drift),
            None => "sync ?".into(),
        }
    }
}

/// A client that is not an AGK session: T3 Claude auto, Hermes profiles.
#[derive(Clone, Debug, PartialEq)]
pub struct Consumer {
    pub label: String,
    pub route: String,
    pub warn: Option<String>,
}

/// A provider without account rows (Hermes, Pi, OpenCode, OpenRouter).
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderLine {
    pub group: ProviderGroup,
    pub name: &'static str,
    pub word: String,
}

/// `system · provider · account` for one session (§6).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionRoute {
    pub system: String,
    pub provider: String,
    pub account: String,
}

impl SessionRoute {
    pub fn cell(&self) -> String {
        let mut parts = vec![self.system.as_str()];
        if self.provider != self.system {
            parts.push(&self.provider);
        }
        parts.push(&self.account);
        parts.join(" · ")
    }
}

/// What the loader needs to know about a session to map its route.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionProbe {
    pub name: String,
    pub rmux_session: String,
    pub family: ProviderFamily,
    pub profile: Option<String>,
    /// `rmux`, `T3`, `Hermes`.
    pub system: &'static str,
    pub live: bool,
}

/// One read of every source, merged.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProvidersSnapshot {
    pub read_at: f64,
    pub sources: Vec<SourceStatus>,
    pub accounts: Vec<AccountRow>,
    pub lines: Vec<ProviderLine>,
    pub ollama_up: Option<bool>,
    pub tunnel_up: Option<bool>,
    pub quota_ok: Option<bool>,
    /// The relay's `updated_at` (its poll), for the age on the rows.
    pub relay_at: Option<f64>,
    pub relay_stale: bool,
    pub policy: Policy,
    pub consumers: Vec<Consumer>,
    pub routes: HashMap<String, SessionRoute>,
    /// Kept for the next read: a failed source keeps these.
    pub relay: Option<RelayProbe>,
    pub quota: Option<QuotaFeed>,
}

impl ProvidersSnapshot {
    pub fn account(&self, id: &str) -> Option<&AccountRow> {
        self.accounts.iter().find(|row| row.id == id)
    }

    pub fn count(&self, group: ProviderGroup) -> usize {
        self.accounts
            .iter()
            .filter(|row| group == ProviderGroup::All || row.kind.group() == group)
            .count()
    }

    /// Visible warnings, most important first (§7).
    pub fn banners(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.tunnel_up == Some(false) {
            out.push(
                "relay tunnel down: T3 and Hermes seat routes fail; plain claude unaffected".into(),
            );
        }
        if self.relay_stale {
            out.push("AGK relay unreachable: rows kept from the last read".into());
        }
        if self.quota_ok == Some(false) {
            out.push("quota feed down: relay data still shown".into());
        }
        if self.policy.rollover && self.policy.llm_usage_running == Some(false) {
            out.push("LLM Usage closed: auto-switch paused".into());
        }
        if let Some(sync) = &self.policy.sync
            && !sync.in_sync
        {
            out.push(format!(
                "sync drift: {} path{} out of sync (agk-provider-sync)",
                sync.drift,
                if sync.drift == 1 { "" } else { "s" }
            ));
        }
        out
    }
}

// -------------------------------------------------------- source parsing

/// One seat as the probe prints it (already masked on AGK).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ProbeAccount {
    pub short: String,
    #[serde(default)]
    pub masked: String,
    pub h5: Option<f32>,
    pub week: Option<f32>,
    pub reset_5h: Option<f64>,
    pub reset_week: Option<f64>,
    pub token_ok: Option<bool>,
    #[serde(default)]
    pub usage_error: bool,
    pub cooldown_until: Option<f64>,
    pub cooldown_kind: Option<String>,
    pub polled_at: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ProbeRole {
    pub seat: Option<String>,
    #[serde(default)]
    pub keys: Vec<String>,
    pub last_resort: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ProbeReleased {
    pub from_role: Option<String>,
    pub reusable_after: Option<f64>,
}

/// The relay's pool, from `scripts/agk_provider_probe.py`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct RelayProbe {
    pub version: u32,
    pub updated_at: Option<f64>,
    pub threshold: Option<f32>,
    pub active: Option<String>,
    pub active_mode: Option<String>,
    #[serde(default)]
    pub accounts: Vec<ProbeAccount>,
    #[serde(default)]
    pub roles: BTreeMap<String, ProbeRole>,
    #[serde(default)]
    pub reserved: Vec<String>,
    #[serde(default)]
    pub released: BTreeMap<String, ProbeReleased>,
    #[serde(default)]
    pub spares: Vec<String>,
    #[serde(default)]
    pub sessions: BTreeMap<String, String>,
}

/// Parses the probe's JSON. Every string is masked again here, so even a
/// probe that leaked an address would not reach the screen.
pub fn parse_probe(text: &str) -> Result<RelayProbe, String> {
    let mut probe: RelayProbe =
        serde_json::from_str(text.trim()).map_err(|_| "probe output unreadable".to_owned())?;
    if probe.version != 1 {
        return Err(format!("probe version {}", probe.version));
    }
    for account in &mut probe.accounts {
        account.short = short_key(&account.short);
        account.masked = mask_text(&account.masked);
        account.h5 = account.h5.map(|value| value.clamp(0.0, 100.0));
        account.week = account.week.map(|value| value.clamp(0.0, 100.0));
    }
    probe.active = probe.active.as_deref().map(short_key);
    probe.sessions.retain(|_, uuid| valid_uuid(uuid));
    Ok(probe)
}

impl RelayProbe {
    pub fn owner(&self, short: &str) -> Owner {
        for (role, entry) in &self.roles {
            if entry.seat.as_deref() == Some(short) || entry.keys.iter().any(|key| key == short) {
                return Owner::Role(role.clone());
            }
        }
        if self.reserved.iter().any(|key| key == short) {
            return Owner::Reserved;
        }
        if let Some(released) = self.released.get(short) {
            return Owner::Released {
                from: released
                    .from_role
                    .clone()
                    .unwrap_or_else(|| "a role".into()),
                after: released.reusable_after,
            };
        }
        if self.spares.iter().any(|key| key == short) {
            return Owner::Spare;
        }
        Owner::NotInPool
    }

    /// The role whose keys include this seat (a literal seat route there
    /// draws on a Studio role).
    pub fn role_of(&self, short: &str) -> Option<&str> {
        self.roles
            .iter()
            .find(|(_, entry)| {
                entry.seat.as_deref() == Some(short) || entry.keys.iter().any(|key| key == short)
            })
            .map(|(role, _)| role.as_str())
    }
}

/// One account of t3-provider-usage's `/quota.json`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuotaAccount {
    pub id: String,
    /// Masked at parse time.
    pub label: String,
    pub h5: Option<f32>,
    pub week: Option<f32>,
    pub reset_5h: Option<f64>,
    pub reset_week: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuotaFeed {
    pub accounts: Vec<QuotaAccount>,
    pub health_ok: Option<bool>,
    pub mode: Option<String>,
}

fn iso_epoch(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => chrono::DateTime::parse_from_rfc3339(text)
            .ok()
            .map(|parsed| parsed.timestamp() as f64),
        _ => None,
    }
}

/// `/quota.json`: labels masked, windows mapped to 5h and week.
pub fn parse_quota(text: &str) -> Result<QuotaFeed, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|_| "quota feed unreadable".to_owned())?;
    let accounts = value["accounts"]
        .as_array()
        .ok_or_else(|| "quota feed without accounts".to_owned())?;
    let mut feed = QuotaFeed::default();
    for account in accounts {
        let Some(id) = account["id"].as_str() else {
            continue;
        };
        let mut row = QuotaAccount {
            id: id.to_owned(),
            label: mask_text(account["label"].as_str().unwrap_or_default()),
            ..QuotaAccount::default()
        };
        for window in account["windows"].as_array().into_iter().flatten() {
            let used = window["usedPercent"]
                .as_f64()
                .map(|value| value.clamp(0.0, 100.0) as f32);
            let reset = iso_epoch(&window["resetsAt"]);
            match window["id"].as_str() {
                Some("five_hour") => (row.h5, row.reset_5h) = (used, reset),
                Some("seven_day") => (row.week, row.reset_week) = (used, reset),
                _ => {}
            }
        }
        feed.accounts.push(row);
    }
    Ok(feed)
}

/// `/health`: `ok` and `mode`.
pub fn parse_quota_health(text: &str) -> Option<(bool, Option<String>)> {
    let value: Value = serde_json::from_str(text).ok()?;
    Some((
        value["ok"].as_bool().unwrap_or(false),
        value["mode"].as_str().map(str::to_owned),
    ))
}

impl QuotaFeed {
    /// The seat key of a `claude-ccN` account.
    pub fn claude_rows(&self) -> impl Iterator<Item = (String, &QuotaAccount)> {
        self.accounts.iter().filter_map(|account| {
            account
                .id
                .strip_prefix("claude-")
                .map(|key| (short_key(key), account))
        })
    }

    pub fn get(&self, id: &str) -> Option<&QuotaAccount> {
        self.accounts.iter().find(|account| account.id == id)
    }
}

/// The live OLED sign-in: `oauthAccount.emailAddress` of ~/.claude.json
/// only, as (short key, masked address).
pub fn parse_sign_in(text: &str) -> Option<(String, String)> {
    let value: Value = serde_json::from_str(text).ok()?;
    let email = value["oauthAccount"]["emailAddress"].as_str()?;
    Some((short_key(email), mask_email(email)))
}

/// One Claude account in OLED's LLM Usage (accounts.json).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LlmAccount {
    pub id: String,
    pub short: String,
    pub masked: String,
    pub in_rollover: bool,
    pub h5: Option<f32>,
    pub week: Option<f32>,
    pub at: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LlmUsage {
    pub accounts: Vec<LlmAccount>,
    /// claude-code.json `email`: who LLM Usage believes is active.
    pub active: Option<String>,
    pub rollover: bool,
    pub threshold: Option<f32>,
}

/// accounts.json: Claude accounts only, names, rollover flag and the last
/// usage figures. No token or digest is read.
pub fn parse_llm_accounts(text: &str) -> Vec<LlmAccount> {
    let Ok(Value::Array(rows)) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    rows.iter()
        .filter(|row| {
            row["provider"]
                .as_str()
                .is_some_and(|provider| provider.to_ascii_lowercase().contains("claude"))
        })
        .filter_map(|row| {
            let email = row["email"].as_str()?;
            let used = |window: &str| {
                row["claudeUsage"][window]["usedPercent"]
                    .as_f64()
                    .map(|value| value.clamp(0.0, 100.0) as f32)
            };
            Some(LlmAccount {
                id: row["id"].as_str().unwrap_or_default().to_owned(),
                short: short_key(email),
                masked: mask_email(email),
                in_rollover: row["inRollover"].as_bool().unwrap_or(false),
                h5: used("session"),
                week: used("weekly"),
                at: row["lastUpdated"].as_f64().map(|swift| swift + SWIFT_EPOCH),
            })
        })
        .collect()
}

/// settings.json: absent means rollover off (§7). The switch key is any
/// boolean whose name says rollover; the threshold any number named so.
pub fn parse_llm_settings(text: Option<&str>) -> (bool, Option<f32>) {
    let Some(value) = text.and_then(|text| serde_json::from_str::<Value>(text).ok()) else {
        return (false, None);
    };
    let Some(object) = value.as_object() else {
        return (false, None);
    };
    let mut on = false;
    let mut threshold = None;
    for (key, value) in object {
        let key = key.to_ascii_lowercase();
        if key.contains("rollover") && !key.contains("threshold") {
            on |= value.as_bool().unwrap_or(false);
        }
        if key.contains("threshold") {
            threshold = value.as_f64().map(|value| value as f32).or(threshold);
        }
    }
    (on, threshold)
}

/// `agk-provider-sync status`, masked line by line.
pub fn parse_sync_status(text: &str) -> SyncState {
    let mut state = SyncState::default();
    for line in text.lines() {
        // Routes are read from the raw line (`route_label` keeps only a
        // seat key); free text is masked before it is kept.
        let line = line.trim();
        if line == "in sync" {
            state.in_sync = true;
            continue;
        }
        if let Some(rest) = line.strip_prefix("OUT OF SYNC") {
            state.in_sync = false;
            state.drift = rest
                .split([',', ' '])
                .filter(|part| part.contains('/'))
                .count()
                .max(1);
            continue;
        }
        let Some((key, value)) = line.split_once(" : ").or_else(|| line.split_once(':')) else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if key.starts_with("T3 Claude auto") {
            state.t3_route = value.split_whitespace().next().map(route_label);
        } else if key.starts_with("T3 rotor chain") {
            state.chain = value
                .trim_matches(['[', ']'])
                .split(',')
                .map(|item| short_key(item.trim().trim_matches(['\'', '"'])))
                .filter(|item| !item.is_empty())
                .collect();
        } else if key.starts_with("Hermes Claude profiles") {
            for part in value.trim_matches(['{', '}']).split(',') {
                if let Some((url, count)) = part.rsplit_once(':') {
                    let url = url.trim().trim_matches(['\'', '"']);
                    if let Ok(count) = count.trim().parse::<usize>() {
                        state.hermes.push((route_label(url), count));
                    }
                }
            }
        } else if key.starts_with("last applied") {
            state.last_applied = Some(mask_text(value));
        }
    }
    state
}

/// A short route word from a base URL: `seat cc9`, `role hermes`,
/// `relay`, `ollama local`, the host otherwise. The URL itself is dropped.
pub fn route_label(url: &str) -> String {
    let url = url.trim().trim_matches(['\'', '"']);
    if let Some((_, rest)) = url.split_once("/seat/") {
        let seat = rest.split(['/', '?']).next().unwrap_or_default();
        return format!("seat {}", short_key(&seat.replace("%40", "@")));
    }
    if let Some((_, rest)) = url.split_once("/role/") {
        let role = rest.split(['/', '?']).next().unwrap_or_default();
        return format!("role {role}");
    }
    if url.contains(":11434") {
        return "ollama local".into();
    }
    if url.contains(":8790") {
        return if url.contains("/anthropic") {
            "role hermes".into()
        } else {
            "relay".into()
        };
    }
    let host = url
        .split("//")
        .nth(1)
        .unwrap_or(url)
        .split(['/', ':'])
        .next()
        .unwrap_or_default();
    if host.contains("nousresearch") {
        "nous".into()
    } else if host.is_empty() {
        "—".into()
    } else {
        mask_text(host)
    }
}

/// The first `base_url:` line of a Hermes config; only that line is kept.
pub fn hermes_base_url(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let line = line.trim();
        line.strip_prefix("base_url:")
            .map(|value| route_label(value.trim()))
    })
}

/// T3 `providerInstances`: the enabled instances that carry an
/// `ANTHROPIC_BASE_URL` (a sensitive entry is skipped), as (id, display
/// name, route). Nothing else of the settings is kept.
pub fn parse_t3_instances(text: &str) -> Vec<(String, String, String)> {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let Some(instances) = value["providerInstances"].as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (id, instance) in instances {
        if instance["enabled"].as_bool() == Some(false) {
            continue;
        }
        let route = instance["environment"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry["sensitive"].as_bool() != Some(true))
            .find(|entry| entry["name"].as_str() == Some("ANTHROPIC_BASE_URL"))
            .and_then(|entry| entry["value"].as_str())
            .map(route_label);
        if let Some(route) = route {
            let name = mask_text(instance["displayName"].as_str().unwrap_or(id));
            out.push((id.clone(), name, route));
        }
    }
    out
}

/// Ollama `/api/tags`: model names and sizes.
pub fn parse_ollama(text: &str) -> Result<Vec<(String, u64)>, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|_| "ollama answer unreadable".to_owned())?;
    Ok(value["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| {
            Some((
                model["name"]
                    .as_str()?
                    .trim_end_matches(":latest")
                    .to_owned(),
                model["size"].as_u64().unwrap_or(0),
            ))
        })
        .collect())
}

/// `ANTHROPIC_BASE_URL` out of a `ps -E` command line, nothing else. The
/// rest of the line (other variables, possibly keys) is dropped here.
pub fn base_url_from_env(command_line: &str) -> Option<String> {
    command_line
        .split_whitespace()
        .find_map(|word| word.strip_prefix("ANTHROPIC_BASE_URL="))
        .filter(|value| !value.is_empty())
        .map(route_label)
}

// ------------------------------------------------------------- merging

/// Everything one load read; `None` is a source not configured or absent.
#[derive(Clone, Debug, Default)]
pub struct SourceInputs {
    pub now: f64,
    pub relay: Option<Result<RelayProbe, String>>,
    pub quota: Option<Result<QuotaFeed, String>>,
    pub sign_in: Option<(String, String)>,
    pub llm_usage: Option<LlmUsage>,
    pub llm_usage_running: Option<bool>,
    pub sync: Option<Result<SyncState, String>>,
    pub t3: Vec<(String, String, String)>,
    /// (profile, route) of every Hermes config with a base URL.
    pub hermes: Vec<(String, String)>,
    pub ollama: Option<Result<Vec<(String, u64)>, String>>,
    pub codex_logged_in: Option<bool>,
    pub tunnel_up: Option<bool>,
    pub installed: Installed,
    /// Session name -> route word of its provider process, when found.
    pub process_routes: HashMap<String, Option<String>>,
    pub switch_cli: bool,
}

/// Which providers are installed on this Mac (PATH and config checks).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Installed {
    pub hermes: bool,
    pub opencode: bool,
    pub pi: bool,
    pub openrouter_key: bool,
}

/// The state of a pool row (§7).
pub fn classify(
    peak: Option<f32>,
    token_ok: Option<bool>,
    usage_error: bool,
    cooldown_until: Option<f64>,
    signed_in: bool,
    now: f64,
) -> AccountState {
    if token_ok == Some(false) {
        return AccountState::Reconnect;
    }
    if let Some(until) = cooldown_until.filter(|until| *until > now) {
        return AccountState::Cooling(until);
    }
    if usage_error {
        // Without a token check, a failing read is a reconnect.
        return if token_ok == Some(true) {
            AccountState::UsageError
        } else {
            AccountState::Reconnect
        };
    }
    match peak {
        Some(peak) if peak >= CAP_PCT => AccountState::AtCap,
        _ if signed_in => AccountState::SignedIn,
        Some(peak) if peak >= NEAR_PCT => AccountState::Near,
        Some(_) => AccountState::Ok,
        None => AccountState::Unknown,
    }
}

fn source(id: &'static str, ok: bool, note: impl Into<String>) -> SourceStatus {
    SourceStatus {
        id,
        ok,
        note: note.into(),
    }
}

/// Merges one load into a snapshot. A failed relay or quota read keeps the
/// previous one, marked stale (§7).
pub fn merge(
    inputs: SourceInputs,
    previous: Option<&ProvidersSnapshot>,
    sessions: &[SessionProbe],
) -> ProvidersSnapshot {
    let now = inputs.now;
    let mut snapshot = ProvidersSnapshot {
        read_at: now,
        tunnel_up: inputs.tunnel_up,
        ..ProvidersSnapshot::default()
    };
    // Relay.
    let (relay, relay_stale) = match inputs.relay {
        Some(Ok(probe)) => {
            snapshot.sources.push(source("AGK relay", true, "ok"));
            (Some(probe), false)
        }
        Some(Err(error)) => {
            snapshot
                .sources
                .push(source("AGK relay", false, format!("ssh failed ({error})")));
            let kept = previous.and_then(|previous| previous.relay.clone());
            let stale = kept.is_some();
            (kept, stale)
        }
        None => {
            snapshot.sources.push(source("AGK relay", false, "off"));
            (None, false)
        }
    };
    snapshot.relay_stale = relay_stale;
    snapshot.relay_at = relay.as_ref().and_then(|relay| relay.updated_at);
    // Quota feed.
    let (quota, quota_stale) = match inputs.quota {
        Some(Ok(feed)) => {
            let ok = feed.health_ok.unwrap_or(true);
            snapshot.quota_ok = Some(ok);
            let note = feed.mode.clone().unwrap_or_else(|| "ok".into());
            snapshot.sources.push(source(
                "quota feed",
                ok,
                if ok { note } else { "health not ok".into() },
            ));
            (Some(feed), false)
        }
        Some(Err(error)) => {
            snapshot.quota_ok = Some(false);
            snapshot
                .sources
                .push(source("quota feed", false, format!("down ({error})")));
            let kept = previous.and_then(|previous| previous.quota.clone());
            let stale = kept.is_some();
            (kept, stale)
        }
        None => (None, false),
    };
    let llm = inputs.llm_usage.unwrap_or_default();
    snapshot.sources.push(source(
        "LLM Usage",
        inputs.llm_usage_running != Some(false),
        match inputs.llm_usage_running {
            Some(true) => "running",
            Some(false) => "closed",
            None => "?",
        },
    ));
    let sync = match inputs.sync {
        Some(Ok(sync)) => {
            snapshot.sources.push(source("sync", true, "ok"));
            Some(sync)
        }
        Some(Err(error)) => {
            snapshot.sources.push(source("sync", false, error));
            None
        }
        None => None,
    };
    if let Some(up) = inputs.tunnel_up {
        snapshot
            .sources
            .push(source("tunnel", up, if up { "ok" } else { "down" }));
    }
    snapshot.policy = Policy {
        signed_in: inputs.sign_in.clone(),
        llm_usage_running: inputs.llm_usage_running,
        rollover: llm.rollover,
        rollover_threshold: llm.threshold,
        relay_threshold: relay.as_ref().and_then(|relay| relay.threshold),
        sync: sync.clone(),
        switch_cli: inputs.switch_cli,
    };
    let signed_short = inputs.sign_in.as_ref().map(|(short, _)| short.clone());

    // Consumers: T3 instances, Hermes profiles grouped by route, the rotor.
    let role_of = |route: &str| -> Option<String> {
        let seat = route.strip_prefix("seat ")?;
        relay
            .as_ref()
            .and_then(|relay| relay.role_of(seat))
            .map(str::to_owned)
    };
    let mut consumers = Vec::new();
    let mut t3_auto = None;
    let mut t3_seats = 0;
    for (id, name, route) in &inputs.t3 {
        if id == "claudeAgent" {
            t3_auto = Some(route.clone());
            consumers.push(Consumer {
                label: "T3 Claude auto".into(),
                route: route.clone(),
                warn: role_of(route).map(|role| format!("uses Studio role seat ({role})")),
            });
        } else if id.starts_with("claude-") {
            t3_seats += 1;
        } else {
            consumers.push(Consumer {
                label: format!("T3 {name}"),
                route: route.clone(),
                warn: None,
            });
        }
    }
    if t3_seats > 0 {
        consumers.push(Consumer {
            label: format!("T3 seat instances {t3_seats}"),
            route: "one literal seat each".into(),
            warn: None,
        });
    }
    let mut hermes_routes: BTreeMap<String, usize> = BTreeMap::new();
    for (_, route) in &inputs.hermes {
        *hermes_routes.entry(route.clone()).or_default() += 1;
    }
    for (route, count) in &hermes_routes {
        consumers.push(Consumer {
            label: format!(
                "Hermes {count} profile{}",
                if *count == 1 { "" } else { "s" }
            ),
            route: route.clone(),
            warn: role_of(route).map(|role| format!("uses Studio role seat ({role})")),
        });
    }
    if let Some(sync) = &sync
        && !sync.chain.is_empty()
    {
        consumers.push(Consumer {
            label: "rotor chain".into(),
            route: sync.chain.join(" → "),
            warn: None,
        });
    }

    // Session routes.
    let hermes_by_profile = inputs
        .hermes
        .iter()
        .cloned()
        .collect::<HashMap<String, String>>();
    for probe in sessions {
        let found = inputs.process_routes.get(&probe.name).cloned().flatten();
        let route = session_route(
            probe,
            found.as_deref(),
            signed_short.as_deref(),
            &hermes_by_profile,
            t3_auto.as_deref(),
        );
        snapshot.routes.insert(probe.name.clone(), route);
    }

    // Claude rows: relay order, then quota feed, then LLM Usage.
    let mut rows: Vec<AccountRow> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut claude_row = |rows: &mut Vec<AccountRow>, short: &str, masked: &str| -> usize {
        if let Some(position) = index.get(short) {
            if rows[*position].masked.is_empty() {
                rows[*position].masked = masked.to_owned();
            }
            return *position;
        }
        rows.push(AccountRow {
            id: format!("claude:{short}"),
            kind: AccountKind::Claude,
            short: short.to_owned(),
            masked: masked.to_owned(),
            state: AccountState::Unknown,
            owner: if relay.is_some() {
                Owner::NotInPool
            } else {
                Owner::Unknown
            },
            readings: Vec::new(),
            used_by: Vec::new(),
            signed_in: signed_short.as_deref() == Some(short),
            token_ok: None,
            usage_error: false,
            llm_usage_id: None,
            in_rollover: false,
            reconnect_uuid: None,
            stale: false,
        });
        index.insert(short.to_owned(), rows.len() - 1);
        rows.len() - 1
    };
    let mut cooldowns: HashMap<usize, f64> = HashMap::new();
    if let Some(relay) = &relay {
        for account in &relay.accounts {
            let at = claude_row(&mut rows, &account.short, &account.masked);
            let row = &mut rows[at];
            row.owner = relay.owner(&account.short);
            row.token_ok = account.token_ok;
            row.usage_error = account.usage_error;
            row.stale = relay_stale;
            row.reconnect_uuid = relay.sessions.get(&account.short).cloned();
            if let Some(until) = account.cooldown_until {
                cooldowns.insert(at, until);
            }
            row.readings.push(Reading {
                source: ReadingSource::Relay,
                h5: account.h5,
                week: account.week,
                at: account.polled_at.or(relay.updated_at),
                reset_5h: account.reset_5h,
                reset_week: account.reset_week,
            });
        }
    }
    if let Some(quota) = &quota {
        for (short, account) in quota.claude_rows() {
            let masked = account
                .label
                .split(" · ")
                .nth(1)
                .map(|part| part.split_whitespace().next().unwrap_or_default())
                .unwrap_or_default()
                .to_owned();
            let at = claude_row(&mut rows, &short, &masked);
            if account.h5.is_some() || account.week.is_some() {
                rows[at].readings.push(Reading {
                    source: ReadingSource::Quota,
                    h5: account.h5,
                    week: account.week,
                    at: None,
                    reset_5h: account.reset_5h,
                    reset_week: account.reset_week,
                });
            }
            rows[at].stale |= quota_stale && relay.is_none();
        }
    }
    for account in &llm.accounts {
        let at = claude_row(&mut rows, &account.short, &account.masked);
        let row = &mut rows[at];
        row.llm_usage_id = (!account.id.is_empty()).then(|| account.id.clone());
        row.in_rollover = account.in_rollover;
        if account.h5.is_some() || account.week.is_some() {
            row.readings.push(Reading {
                source: ReadingSource::LlmUsage,
                h5: account.h5,
                week: account.week,
                at: account.at,
                reset_5h: None,
                reset_week: None,
            });
        }
    }
    if let Some((short, masked)) = &inputs.sign_in {
        claude_row(&mut rows, short, masked);
    }
    // Who uses each seat.
    let mut session_counts: HashMap<String, usize> = HashMap::new();
    for route in snapshot.routes.values() {
        let account = route.account.trim_end_matches('*');
        let account = account.strip_prefix("seat ").unwrap_or(account);
        *session_counts.entry(account.to_owned()).or_default() += 1;
    }
    for (position, row) in rows.iter_mut().enumerate() {
        if row.signed_in {
            row.used_by.push("OLED".into());
        }
        if t3_auto.as_deref() == Some(&format!("seat {}", row.short)) {
            row.used_by.push("T3 auto".into());
        }
        for (route, count) in &hermes_routes {
            if route == &format!("seat {}", row.short) {
                row.used_by.push(format!("Hermes {count}"));
            }
        }
        if let Some(sync) = &sync
            && let Some(rank) = sync.chain.iter().position(|seat| *seat == row.short)
            && rank > 0
        {
            row.used_by.push(format!("rotor #{}", rank + 1));
        }
        if matches!(row.owner, Owner::Role(_)) {
            row.used_by.push("Studio".into());
        }
        if let Some(count) = session_counts.get(&row.short) {
            row.used_by.push(format!(
                "{count} session{}",
                if *count == 1 { "" } else { "s" }
            ));
        }
        row.state = classify(
            row.primary().and_then(Reading::peak),
            row.token_ok,
            row.usage_error,
            cooldowns.get(&position).copied(),
            row.signed_in,
            now,
        );
    }
    // The live sign-in first, then the relay's order.
    rows.sort_by_key(|row| !row.signed_in);

    // Codex.
    let codex_quota = quota.as_ref().and_then(|quota| quota.get("codex"));
    if codex_quota.is_some() || inputs.codex_logged_in.is_some() {
        let masked = codex_quota
            .and_then(|account| account.label.split(" · ").nth(1))
            .map(|part| {
                part.split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
            .unwrap_or_default();
        let sessions = sessions
            .iter()
            .filter(|probe| probe.family == ProviderFamily::Codex && probe.live)
            .count();
        rows.push(AccountRow {
            id: "codex".into(),
            kind: AccountKind::Codex,
            short: "codex".into(),
            masked,
            state: match inputs.codex_logged_in {
                Some(true) => AccountState::SignedIn,
                Some(false) => AccountState::SignedOut,
                None => AccountState::Unknown,
            },
            owner: Owner::OledLogin,
            readings: codex_quota
                .map(|account| Reading {
                    source: ReadingSource::Quota,
                    h5: account.h5,
                    week: account.week,
                    at: None,
                    reset_5h: account.reset_5h,
                    reset_week: account.reset_week,
                })
                .into_iter()
                .collect(),
            used_by: (sessions > 0)
                .then(|| format!("{sessions} session{}", if sessions == 1 { "" } else { "s" }))
                .into_iter()
                .collect(),
            signed_in: false,
            token_ok: None,
            usage_error: false,
            llm_usage_id: None,
            in_rollover: false,
            reconnect_uuid: None,
            stale: false,
        });
    }

    // Local models.
    match inputs.ollama {
        Some(Ok(models)) => {
            snapshot.ollama_up = Some(true);
            snapshot.sources.push(source("Ollama", true, "up"));
            let unlock = sessions
                .iter()
                .filter(|probe| probe.family == ProviderFamily::Unlock && probe.live)
                .count();
            for (name, size) in models {
                let used_by = if name.starts_with("qwen-unlocked") {
                    vec![format!(
                        "Unlock · {unlock} session{}",
                        if unlock == 1 { "" } else { "s" }
                    )]
                } else {
                    Vec::new()
                };
                rows.push(AccountRow {
                    id: format!("local:{name}"),
                    kind: AccountKind::Local,
                    short: name,
                    masked: if size > 0 {
                        format!("{} GB", (size as f64 / 1e9).round())
                    } else {
                        String::new()
                    },
                    state: AccountState::Ready,
                    owner: Owner::Local,
                    readings: Vec::new(),
                    used_by,
                    signed_in: false,
                    token_ok: None,
                    usage_error: false,
                    llm_usage_id: None,
                    in_rollover: false,
                    reconnect_uuid: None,
                    stale: false,
                });
            }
        }
        Some(Err(_)) => {
            snapshot.ollama_up = Some(false);
            snapshot.sources.push(source("Ollama", false, "down"));
        }
        None => {}
    }
    snapshot.accounts = rows;

    // Providers without accounts.
    let hermes_word = match quota.as_ref().and_then(|quota| quota.get("hermes")) {
        Some(account) => {
            let label = account
                .label
                .trim_end_matches(" (no quota feed)")
                .replace(" · ", " ");
            format!("{label} · no quota feed")
        }
        None if inputs.installed.hermes => "installed · no quota feed".into(),
        None => "not installed".into(),
    };
    snapshot.lines = vec![
        ProviderLine {
            group: ProviderGroup::Hermes,
            name: "Hermes",
            word: hermes_word,
        },
        ProviderLine {
            group: ProviderGroup::Other,
            name: "Pi",
            word: if inputs.installed.pi {
                "installed · no installer action yet".into()
            } else {
                "not installed".into()
            },
        },
        ProviderLine {
            group: ProviderGroup::Other,
            name: "OpenCode",
            word: if inputs.installed.opencode {
                "installed".into()
            } else {
                "not installed".into()
            },
        },
        ProviderLine {
            group: ProviderGroup::Other,
            name: "OpenRouter",
            word: if inputs.installed.openrouter_key {
                "key set".into()
            } else {
                "no key".into()
            },
        },
    ];
    snapshot.consumers = consumers;
    snapshot.relay = relay;
    snapshot.quota = quota;
    snapshot
}

/// The route of one session (§6): a literal seat or role from the process
/// environment, plain `claude` following the live sign-in (`*`), the Hermes
/// profile's base URL, local Qwen for Unlock, the Codex login, `—` for a
/// shell.
pub fn session_route(
    probe: &SessionProbe,
    process_route: Option<&str>,
    signed_in: Option<&str>,
    hermes: &HashMap<String, String>,
    t3_auto: Option<&str>,
) -> SessionRoute {
    let provider = probe.family.label();
    let account = match &probe.family {
        ProviderFamily::Claude | ProviderFamily::Agent => match process_route {
            Some(route) => route.to_owned(),
            None if probe.system == "T3" => t3_auto.unwrap_or("T3 route").to_owned(),
            None if probe.family == ProviderFamily::Agent => "—".into(),
            None => signed_in.map_or_else(|| "sign-in?".into(), |short| format!("{short}*")),
        },
        ProviderFamily::Unlock => "local qwen-unlocked".into(),
        ProviderFamily::Hermes => process_route
            .map(str::to_owned)
            .or_else(|| {
                hermes
                    .get(probe.profile.as_deref().unwrap_or("main"))
                    .cloned()
            })
            .unwrap_or_else(|| "profile route".into()),
        ProviderFamily::Codex => "codex login".into(),
        ProviderFamily::OpenRouter => "OpenRouter key".into(),
        ProviderFamily::OpenCode => "opencode login".into(),
        ProviderFamily::Pi => "pi login".into(),
        ProviderFamily::Shell | ProviderFamily::Other(_) => "—".into(),
    };
    let system = if matches!(
        probe.family,
        ProviderFamily::Hermes | ProviderFamily::Unlock
    ) && probe.system == "rmux"
    {
        "Hermes"
    } else {
        probe.system
    };
    SessionRoute {
        system: system.into(),
        provider,
        account,
    }
}

// ------------------------------------------------------ the action sheet

/// What the view can do with a row. Changes are delegated (§3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProviderAction {
    /// A visible session running a [`ProviderCommand`].
    Session(ProviderCommand),
    /// A non-interactive delegated command (opening LLM Usage, the switch
    /// then the sync).
    Run(ProviderCommand),
    /// Disconnect: the Discord instruction, after typing the short key.
    Disconnect { short: String },
    /// Copy the short id (never the email).
    Copy(String),
    /// Only a status line.
    Say(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SheetItem {
    pub label: String,
    pub action: Option<ProviderAction>,
    /// Why the item is disabled, shown after it.
    pub reason: Option<String>,
}

fn item(label: &str, action: ProviderAction) -> SheetItem {
    SheetItem {
        label: label.into(),
        action: Some(action),
        reason: None,
    }
}

fn disabled(label: &str, reason: impl Into<String>) -> SheetItem {
    SheetItem {
        label: label.into(),
        action: None,
        reason: Some(reason.into()),
    }
}

/// `u` on a row: refused with a reason, or the action to run.
pub fn use_on_oled(row: &AccountRow, policy: &Policy) -> Result<ProviderAction, String> {
    if row.kind != AccountKind::Claude {
        return Err("Use on OLED is for Claude accounts".into());
    }
    if row.signed_in {
        return Err(format!("{} is already the OLED sign-in", row.short));
    }
    if let Some(role) = row.studio_role() {
        return Err(format!("Studio seat (role {role}) · OLED has its own pool"));
    }
    let Some(id) = row.llm_usage_id.clone() else {
        return Err(format!(
            "{} is not in OLED LLM Usage · add it there first",
            row.short
        ));
    };
    if policy.switch_cli {
        Ok(ProviderAction::Run(ProviderCommand::SwitchClaude {
            account_id: id,
        }))
    } else {
        Ok(ProviderAction::Run(ProviderCommand::OpenLlmUsage))
    }
}

/// `d` on a row: refused for `x` and the live sign-in (§3).
pub fn disconnect(row: &AccountRow) -> Result<ProviderAction, String> {
    if row.kind != AccountKind::Claude {
        return Err("Disconnect is for Claude pool accounts; Codex logs out with ⏎".into());
    }
    if row.short == "x" {
        return Err("x is the owner's account and is never disconnected from AGK".into());
    }
    if row.signed_in {
        return Err(format!(
            "{} is the OLED sign-in · switch first, then disconnect",
            row.short
        ));
    }
    Ok(ProviderAction::Disconnect {
        short: row.short.clone(),
    })
}

/// `c` on a row: reconnect on AGK in place (CLAA_UUID).
pub fn reconnect(row: &AccountRow) -> Result<ProviderAction, String> {
    if row.kind == AccountKind::Codex {
        return Ok(ProviderAction::Session(ProviderCommand::CodexLogin));
    }
    if row.kind != AccountKind::Claude {
        return Err("Local models have no account".into());
    }
    let Some(uuid) = row.reconnect_uuid.clone() else {
        return Err("no AGK sign-in folder · use LLM Usage".into());
    };
    if !seat_shaped(&row.short) {
        return Err("only pool seats reconnect from AGK".into());
    }
    Ok(ProviderAction::Session(ProviderCommand::ClaudeReconnect {
        short: row.short.clone(),
        uuid,
    }))
}

/// The action sheet: only valid actions, and the reason for any other.
pub fn sheet(row: &AccountRow, policy: &Policy) -> Vec<SheetItem> {
    let mut items = Vec::new();
    match row.kind {
        AccountKind::Claude => {
            match reconnect(row) {
                Ok(action) => items.push(item("Reconnect on AGK (claude-add-account)", action)),
                Err(reason) => items.push(disabled("Reconnect on AGK", reason)),
            }
            items.push(item(
                "Reconnect in LLM Usage (OLED)",
                ProviderAction::Run(ProviderCommand::OpenLlmUsage),
            ));
            match use_on_oled(row, policy) {
                Ok(action) => items.push(item("Use on OLED", action)),
                Err(reason) => items.push(disabled("Use on OLED", reason)),
            }
            match disconnect(row) {
                Ok(action) => items.push(item("Disconnect · via Discord /accounts", action)),
                Err(reason) => items.push(disabled("Disconnect", reason)),
            }
        }
        AccountKind::Codex => {
            items.push(item(
                "Log in (codex login)",
                ProviderAction::Session(ProviderCommand::CodexLogin),
            ));
            items.push(item(
                "Log out (codex logout)",
                ProviderAction::Session(ProviderCommand::CodexLogout),
            ));
        }
        AccountKind::Local => {
            items.push(item(
                "Start Unlock (n, then u)",
                ProviderAction::Say("n opens the launcher; u picks Unlock (local Qwen)".into()),
            ));
        }
    }
    items.push(item(
        "Copy short id",
        ProviderAction::Copy(row.short.clone()),
    ));
    items
}

// ------------------------------------------------ the command whitelist

/// The closed whitelist of delegated commands (§3). Nothing else can be
/// built: no claude-rollover subcommand, no free text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProviderCommand {
    /// `ssh -t agk-shell 'BROWSER=/usr/bin/true ~/.local/bin/claude-add-account <email> <short>'`.
    ClaudeAdd {
        email: String,
    },
    /// The same with `CLAA_UUID=<folder>`: a reconnect in place.
    ClaudeReconnect {
        short: String,
        uuid: String,
    },
    CodexLogin,
    CodexLogout,
    /// `open -a "LLM Usage"`.
    OpenLlmUsage,
    /// LLM Usage `--switch-claude <id>`, then `agk-provider-sync --force`
    /// (only when the CLI exists, decision 4).
    SwitchClaude {
        account_id: String,
    },
}

pub const LLM_USAGE_APP: &str = "LLM Usage";

impl ProviderCommand {
    /// The argv, validated. `home` is the Mac's home for the local paths.
    pub fn argv(&self, home: &Path) -> Result<Vec<String>, String> {
        match self {
            Self::ClaudeAdd { email } => {
                let email = email.trim().to_ascii_lowercase();
                if !valid_pool_email(&email) {
                    return Err(format!("only {POOL_DOMAIN} addresses can be added"));
                }
                let short = email.split('@').next().unwrap_or_default();
                if !seat_shaped(short) {
                    return Err("the address must be a pool seat such as cc13@…".into());
                }
                Ok(vec![
                    "ssh".into(),
                    "-t".into(),
                    "agk-shell".into(),
                    format!(
                        "BROWSER=/usr/bin/true ~/.local/bin/claude-add-account {email} {short}"
                    ),
                ])
            }
            Self::ClaudeReconnect { short, uuid } => {
                if !seat_shaped(short) || !valid_uuid(uuid) {
                    return Err("reconnect needs a pool seat and its sign-in folder".into());
                }
                Ok(vec![
                    "ssh".into(),
                    "-t".into(),
                    "agk-shell".into(),
                    format!(
                        "CLAA_UUID={uuid} BROWSER=/usr/bin/true ~/.local/bin/claude-add-account {short}@{POOL_DOMAIN} {short}"
                    ),
                ])
            }
            Self::CodexLogin => Ok(vec!["codex".into(), "login".into()]),
            Self::CodexLogout => Ok(vec!["codex".into(), "logout".into()]),
            Self::OpenLlmUsage => Ok(vec![
                "/usr/bin/open".into(),
                "-a".into(),
                LLM_USAGE_APP.into(),
            ]),
            Self::SwitchClaude { account_id } => {
                if !valid_account_id(account_id) {
                    return Err("unknown LLM Usage account".into());
                }
                Ok(vec![
                    llm_usage_binary(home).display().to_string(),
                    "--switch-claude".into(),
                    account_id.clone(),
                ])
            }
        }
    }

    /// The session name of a visible command.
    pub fn session_name(&self) -> String {
        match self {
            Self::ClaudeAdd { email } => format!(
                "add-{}",
                email
                    .split('@')
                    .next()
                    .unwrap_or("claude")
                    .to_ascii_lowercase()
            ),
            Self::ClaudeReconnect { short, .. } => format!("reconnect-{short}"),
            Self::CodexLogin => "codex-login".into(),
            Self::CodexLogout => "codex-logout".into(),
            Self::OpenLlmUsage => "llm-usage".into(),
            Self::SwitchClaude { .. } => "switch-claude".into(),
        }
    }
}

/// The sync after a switch: `agk-provider-sync --force`.
pub fn sync_force_argv(home: &Path) -> Vec<String> {
    vec![
        "/usr/bin/python3".into(),
        home.join(".local/bin/agk-provider-sync")
            .display()
            .to_string(),
        "--force".into(),
    ]
}

pub fn llm_usage_binary(home: &Path) -> PathBuf {
    home.join("Applications/LLM Usage.app/Contents/MacOS/LLM Usage")
}

/// One argv as a line a shell reads back as the same words.
pub fn shell_line(argv: &[String]) -> String {
    argv.iter()
        .map(|word| {
            if !word.is_empty()
                && word
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./=@:%+,".contains(c))
            {
                word.clone()
            } else {
                format!("'{}'", word.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Runs the switch, then the sync only when the switch exited 0 (§3).
pub fn switch_then_sync(
    account_id: &str,
    home: &Path,
    run: &dyn Fn(&[String]) -> Result<i32, String>,
) -> Result<String, String> {
    let switch = ProviderCommand::SwitchClaude {
        account_id: account_id.to_owned(),
    }
    .argv(home)?;
    match run(&switch)? {
        0 => {}
        code => return Err(format!("LLM Usage refused the switch (exit {code})")),
    }
    match run(&sync_force_argv(home))? {
        0 => Ok("Switched the OLED sign-in · agk-provider-sync ran".into()),
        code => Err(format!(
            "switched, but agk-provider-sync failed (exit {code})"
        )),
    }
}

// ---------------------------------------------------------------- loading

/// Where the loader reads; tests point it at fixtures.
#[derive(Clone, Debug)]
pub struct ProviderEnv {
    pub home: PathBuf,
    /// The ssh host of the relay probe; `None` skips it.
    pub ssh_target: Option<String>,
    pub quota_port: Option<u16>,
    pub ollama_port: Option<u16>,
    pub tunnel_port: Option<u16>,
    /// Run `agk-provider-sync status`, `codex login status`, `pgrep` and
    /// `ps`; off in fixtures.
    pub commands: bool,
    pub path: Vec<PathBuf>,
}

impl ProviderEnv {
    /// The real Mac. `AGK_PROVIDER_SSH=off` (or another host) changes the
    /// probe target; `AGK_PROVIDERS_OFFLINE=1` keeps every network and
    /// command read off (sandbox click-throughs).
    pub fn discover() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let offline = std::env::var("AGK_PROVIDERS_OFFLINE").is_ok_and(|value| value == "1");
        let ssh_target = match std::env::var("AGK_PROVIDER_SSH") {
            Ok(value) if value == "off" || value.is_empty() => None,
            Ok(value) => Some(value),
            Err(_) => Some("agk-shell".into()),
        };
        Self {
            home,
            ssh_target: ssh_target.filter(|_| !offline),
            quota_port: (!offline).then_some(3781),
            ollama_port: (!offline).then_some(11434),
            tunnel_port: (!offline).then_some(8790),
            commands: !offline,
            path: std::env::var_os("PATH")
                .map(|path| std::env::split_paths(&path).collect())
                .unwrap_or_default(),
        }
    }

    fn on_path(&self, name: &str) -> bool {
        self.path.iter().any(|dir| dir.join(name).is_file())
    }
}

/// Runs an argv with a deadline; stdout capped at 1 MiB, stderr dropped.
pub fn run_capture(
    argv: &[String],
    stdin: Option<&[u8]>,
    timeout: Duration,
) -> Result<(i32, String), String> {
    let (program, args) = argv.split_first().ok_or("empty command")?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| format!("{program} not found"))?;
    if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let input = input.to_vec();
        std::thread::spawn(move || {
            let _ = pipe.write_all(&input);
        });
    }
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    let reader = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = (&mut stdout).take(1 << 20).read_to_end(&mut buffer);
        buffer
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("timeout".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => return Err(error.to_string()),
        }
    };
    let output = reader.join().unwrap_or_default();
    Ok((
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output).into_owned(),
    ))
}

/// A plain HTTP/1.0 GET on 127.0.0.1 with a deadline; no redirect is
/// followed and nothing but the path and the host header is sent.
pub fn http_get(port: u16, path: &str, timeout: Duration) -> Result<String, String> {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, timeout).map_err(|_| "down")?;
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();
    let request = format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .map_err(|_| "write failed")?;
    let mut buffer = Vec::new();
    stream
        .take(2 << 20)
        .read_to_end(&mut buffer)
        .map_err(|_| "timeout")?;
    let text = String::from_utf8_lossy(&buffer);
    let (head, body) = text.split_once("\r\n\r\n").ok_or("no answer")?;
    let status = head.lines().next().unwrap_or_default();
    if !status
        .split_whitespace()
        .nth(1)
        .is_some_and(|code| code == "200")
    {
        return Err(format!(
            "status {}",
            status.split_whitespace().nth(1).unwrap_or("?")
        ));
    }
    Ok(body.to_owned())
}

/// The relay tunnel: a TCP connect, then close. No byte is sent: an HTTP
/// request on 8790 would be forwarded to api.anthropic.com.
pub fn tunnel_check(port: u16, timeout: Duration) -> bool {
    TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), timeout).is_ok()
}

fn read_small(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if metadata.len() > (8 << 20) {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// True when the installed LLM Usage binary names `--switch-claude`. The
/// scan is cached by size and mtime, so it runs once per build.
pub fn switch_cli_available(binary: &Path) -> bool {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<(PathBuf, u64, std::time::SystemTime, bool)>> = Mutex::new(None);
    let Ok(metadata) = std::fs::metadata(binary) else {
        return false;
    };
    let modified = metadata.modified().unwrap_or(std::time::UNIX_EPOCH);
    let mut cache = CACHE.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some((path, len, mtime, found)) = cache.as_ref()
        && path == binary
        && *len == metadata.len()
        && *mtime == modified
    {
        return *found;
    }
    let found = metadata.len() < (256 << 20)
        && std::fs::read(binary).is_ok_and(|bytes| {
            bytes
                .windows(b"--switch-claude".len())
                .any(|window| window == b"--switch-claude")
        });
    *cache = Some((binary.to_owned(), metadata.len(), modified, found));
    found
}

fn provider_process(comm: &str) -> bool {
    let base = comm.rsplit('/').next().unwrap_or(comm);
    matches!(base, "claude" | "hermes" | "node")
        || (base.chars().next().is_some_and(|c| c.is_ascii_digit()) && base.contains('.'))
}

/// The provider process of a pane: the pane process itself when the
/// provider is the pane command (how AGK and RMUX start `claude`), else
/// the first provider process below it (a shell that ran `claude`).
fn provider_pid(
    root: u32,
    comms: &HashMap<u32, String>,
    children: &HashMap<u32, Vec<u32>>,
) -> Option<u32> {
    if comms.get(&root).is_some_and(|comm| provider_process(comm)) {
        return Some(root);
    }
    let mut queue = vec![root];
    let mut seen = HashSet::new();
    while let Some(pid) = queue.pop() {
        if !seen.insert(pid) || seen.len() > 256 {
            continue;
        }
        for child in children.get(&pid).into_iter().flatten() {
            if comms.get(child).is_some_and(|comm| provider_process(comm)) {
                return Some(*child);
            }
            queue.push(*child);
        }
    }
    None
}

/// Session name -> provider process route, from `rmux list-panes` pane
/// pids and two `ps` calls. Only `ANTHROPIC_BASE_URL` is kept.
fn process_routes(sessions: &[SessionProbe]) -> HashMap<String, Option<String>> {
    let mut out = HashMap::new();
    let wanted = sessions
        .iter()
        .filter(|probe| {
            probe.live
                && probe.system == "rmux"
                && matches!(
                    probe.family,
                    ProviderFamily::Claude | ProviderFamily::Hermes | ProviderFamily::Agent
                )
        })
        .collect::<Vec<_>>();
    if wanted.is_empty() {
        return out;
    }
    let format = "#{session_name}\t#{pane_pid}".to_owned();
    let Ok((0, panes)) = run_capture(
        &[
            "rmux".into(),
            "list-panes".into(),
            "-a".into(),
            "-F".into(),
            format,
        ],
        None,
        Duration::from_secs(2),
    ) else {
        return out;
    };
    let mut pane_pids: HashMap<&str, u32> = HashMap::new();
    for line in panes.lines() {
        if let Some((name, pid)) = line.split_once('\t')
            && let Ok(pid) = pid.trim().parse()
        {
            pane_pids.entry(name).or_insert(pid);
        }
    }
    let Ok((0, table)) = run_capture(
        &[
            "ps".into(),
            "-A".into(),
            "-o".into(),
            "pid=,ppid=,comm=".into(),
        ],
        None,
        Duration::from_secs(2),
    ) else {
        return out;
    };
    let mut comms: HashMap<u32, String> = HashMap::new();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for line in table.lines() {
        let mut fields = line.split_whitespace();
        let (Some(pid), Some(ppid)) = (fields.next(), fields.next()) else {
            continue;
        };
        let comm = fields.collect::<Vec<_>>().join(" ");
        if let (Ok(pid), Ok(ppid)) = (pid.parse(), ppid.parse()) {
            children.entry(ppid).or_default().push(pid);
            comms.insert(pid, comm);
        }
    }
    let mut targets: Vec<(String, u32)> = Vec::new();
    for probe in wanted {
        let Some(root) = pane_pids.get(probe.rmux_session.as_str()) else {
            continue;
        };
        if let Some(pid) = provider_pid(*root, &comms, &children) {
            targets.push((probe.name.clone(), pid));
        }
    }
    if targets.is_empty() {
        return out;
    }
    let pids = targets
        .iter()
        .map(|(_, pid)| pid.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let Ok((_, environ)) = run_capture(
        &[
            "ps".into(),
            "-E".into(),
            "-ww".into(),
            "-o".into(),
            "pid=,command=".into(),
            "-p".into(),
            pids,
        ],
        None,
        Duration::from_secs(2),
    ) else {
        return out;
    };
    let mut by_pid: HashMap<u32, Option<String>> = HashMap::new();
    for line in environ.lines() {
        let line = line.trim_start();
        let (pid, rest) = line.split_once(' ').unwrap_or((line, ""));
        if let Ok(pid) = pid.parse() {
            // The rest of the line is dropped right here.
            by_pid.insert(pid, base_url_from_env(rest));
        }
    }
    for (name, pid) in targets {
        out.insert(name, by_pid.remove(&pid).flatten());
    }
    out
}

/// One read of every source; runs on the blocking pool (jobs.rs).
pub fn load(
    env: &ProviderEnv,
    sessions: &[SessionProbe],
    previous: Option<&ProvidersSnapshot>,
    now: f64,
) -> ProvidersSnapshot {
    let support = env.home.join("Library/Application Support/OpenAIQuotaBar");
    std::thread::scope(|scope| {
        // The ssh probe is the slow one: it runs beside every other read.
        let relay = env.ssh_target.as_ref().map(|target| {
            let target = target.clone();
            scope.spawn(move || {
                let argv = [
                    "ssh",
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=5",
                    "-T",
                    target.as_str(),
                    "python3 -I -",
                ]
                .map(String::from);
                match run_capture(&argv, Some(PROBE_SCRIPT.as_bytes()), Duration::from_secs(8)) {
                    Ok((0, output)) => parse_probe(&output),
                    Ok((code, _)) => Err(format!("exit {code}")),
                    Err(error) => Err(error),
                }
            })
        });
        let mut inputs = SourceInputs {
            now,
            ..SourceInputs::default()
        };
        if let Some(port) = env.quota_port {
            let timeout = Duration::from_secs(2);
            inputs.quota = Some(http_get(port, "/quota.json", timeout).and_then(|body| {
                let mut feed = parse_quota(&body)?;
                if let Some((ok, mode)) = http_get(port, "/health", timeout)
                    .ok()
                    .as_deref()
                    .and_then(parse_quota_health)
                {
                    feed.health_ok = Some(ok);
                    feed.mode = mode;
                }
                Ok(feed)
            }));
        }
        inputs.sign_in = read_small(&env.home.join(".claude.json"))
            .as_deref()
            .and_then(parse_sign_in);
        let accounts = read_small(&support.join("accounts.json"));
        let active = read_small(&support.join("claude-code.json"))
            .as_deref()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .and_then(|value| value["email"].as_str().map(short_key));
        let settings = read_small(&support.join("settings.json"));
        let (rollover, threshold) = parse_llm_settings(settings.as_deref());
        if accounts.is_some() || settings.is_some() {
            inputs.llm_usage = Some(LlmUsage {
                accounts: accounts
                    .as_deref()
                    .map(parse_llm_accounts)
                    .unwrap_or_default(),
                active,
                rollover,
                threshold,
            });
        }
        if let Some(text) = read_small(&env.home.join(".t3/userdata/settings.json")) {
            inputs.t3 = parse_t3_instances(&text);
        }
        let hermes = env.home.join(".hermes");
        if let Some(route) = read_small(&hermes.join("config.yaml"))
            .as_deref()
            .and_then(hermes_base_url)
        {
            inputs.hermes.push(("main".into(), route));
        }
        if let Ok(entries) = std::fs::read_dir(hermes.join("profiles")) {
            let mut profiles = entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .collect::<Vec<_>>();
            profiles.sort();
            for profile in profiles.into_iter().take(200) {
                let name = profile
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if let Some(route) = read_small(&profile.join("config.yaml"))
                    .as_deref()
                    .and_then(hermes_base_url)
                {
                    inputs.hermes.push((name, route));
                }
            }
        }
        if let Some(port) = env.ollama_port {
            inputs.ollama = Some(
                http_get(port, "/api/tags", Duration::from_secs(1))
                    .and_then(|body| parse_ollama(&body)),
            );
        }
        if let Some(port) = env.tunnel_port {
            inputs.tunnel_up = Some(tunnel_check(port, Duration::from_millis(500)));
        }
        inputs.installed = Installed {
            hermes: env.on_path("hermes") || hermes.join("config.yaml").is_file(),
            opencode: env.on_path("opencode"),
            pi: env.on_path("pi"),
            openrouter_key: read_small(&hermes.join(".env")).is_some_and(|text| {
                text.lines().any(|line| {
                    line.trim()
                        .strip_prefix("OPENROUTER_API_KEY=")
                        .is_some_and(|value| !value.trim().trim_matches(['"', '\'']).is_empty())
                })
            }),
        };
        inputs.switch_cli = switch_cli_available(&llm_usage_binary(&env.home));
        if env.commands {
            let sync = env.home.join(".local/bin/agk-provider-sync");
            if sync.is_file() {
                inputs.sync = Some(
                    run_capture(
                        &[
                            "/usr/bin/python3".into(),
                            sync.display().to_string(),
                            "status".into(),
                        ],
                        None,
                        Duration::from_secs(5),
                    )
                    .and_then(|(code, output)| match code {
                        0 => Ok(parse_sync_status(&output)),
                        code => Err(format!("status exit {code}")),
                    }),
                );
            }
            inputs.llm_usage_running = run_capture(
                &["/usr/bin/pgrep".into(), "-x".into(), LLM_USAGE_APP.into()],
                None,
                Duration::from_secs(2),
            )
            .ok()
            .map(|(code, _)| code == 0);
            if env.on_path("codex") {
                inputs.codex_logged_in = run_capture(
                    &["codex".into(), "login".into(), "status".into()],
                    None,
                    Duration::from_secs(5),
                )
                .ok()
                .map(|(code, output)| {
                    code == 0 && output.to_ascii_lowercase().contains("logged in")
                });
            }
            inputs.process_routes = process_routes(sessions);
        }
        inputs.relay = relay.map(|handle| {
            handle
                .join()
                .unwrap_or_else(|_| Err("probe thread failed".into()))
        });
        merge(inputs, previous, sessions)
    })
}

/// Fixtures shared by the Providers tests here and in input.rs, ui.rs and
/// main.rs: a relay probe, a quota feed and LLM Usage with seats in every
/// state. Every address is a fixture.
#[cfg(test)]
pub mod fixtures {
    use super::*;

    pub const PROBE: &str = r#"{"version":1,"updated_at":1796570000.0,"threshold":95.0,
      "active":"cc9","active_mode":"fable",
      "accounts":[
        {"short":"x","masked":"x***@agentik-os.com","h5":95.0,"week":89.0,"token_ok":true,"usage_error":false},
        {"short":"cc9","masked":"c***@agentik-os.com","h5":41.0,"week":62.0,"token_ok":true,"usage_error":false,"polled_at":1796569990.0},
        {"short":"cc12","masked":"c***@agentik-os.com","h5":22.0,"week":48.0,"token_ok":true},
        {"short":"cc4","masked":"c***@agentik-os.com","h5":86.0,"week":71.0,"token_ok":true},
        {"short":"cc5","masked":"c***@agentik-os.com","h5":null,"week":null,"token_ok":false},
        {"short":"cc7","masked":"c***@agentik-os.com","h5":20.0,"week":30.0,"token_ok":true,"cooldown_until":1796579999.0},
        {"short":"cc2","masked":"c***@agentik-os.com"}
      ],
      "roles":{"hermes":{"seat":"cc9","keys":["cc9"],"last_resort":"x"},
               "missions":{"seat":"cc12","keys":["cc7","cc12"]},
               "tester-reviewer":{"seat":"cc4","keys":["cc4"]},
               "default":{"seat":"cc8","keys":["cc5","cc8"]}},
      "reserved":["x"],"released":{"cc7":{"from_role":"missions","reusable_after":null}},
      "spares":["cc2"],"sessions":{"cc5":"0E5A1C2B-1111-4222-8333-944455556666","cc4":"not-a-uuid"}}"#;

    pub const QUOTA: &str = r#"{"version":1,"accounts":[
      {"id":"claude-cc9","label":"cc9 · cc9@agentik-os.com","providerInstanceId":"claude-cc9",
       "windows":[{"id":"five_hour","kind":"session","label":"5h","usedPercent":40,"resetsAt":"2026-12-06T18:20:00Z"},
                  {"id":"seven_day","kind":"weekly","label":"Weekly","usedPercent":61}]},
      {"id":"claude-cc13","label":"cc13 · cc13@agentik-os.com (no reading)","providerInstanceId":"claude-cc13","windows":[]},
      {"id":"codex","label":"codex · owner@agentik-os.com","providerInstanceId":"codex",
       "windows":[{"id":"seven_day","usedPercent":34}]},
      {"id":"hermes","label":"nous · openai/gpt-6.1-sol (no quota feed)","providerInstanceId":"hermes","windows":[]}
    ]}"#;

    pub const LLM: &str = r#"[
      {"id":"A-1","provider":"OpenAI","connection":"codex","email":"owner@agentik-os.com"},
      {"id":"B-2","provider":"Claude Code","connection":"claude","email":"cc9@agentik-os.com","inRollover":true,
       "claudeUsage":{"session":{"usedPercent":58},"weekly":{"usedPercent":62}},"lastUpdated":818281854.0},
      {"id":"C-3","provider":"Claude Code","connection":"claude","email":"cc20@agentik-os.com",
       "claudeUsage":{"session":{"usedPercent":10},"weekly":{"usedPercent":20}}}
    ]"#;

    pub fn inputs() -> SourceInputs {
        SourceInputs {
            now: 1_796_570_030.0,
            relay: Some(parse_probe(PROBE)),
            quota: Some(parse_quota(QUOTA)),
            sign_in: Some(("cc9".into(), "c***@agentik-os.com".into())),
            llm_usage: Some(LlmUsage {
                accounts: parse_llm_accounts(LLM),
                active: Some("cc9".into()),
                rollover: false,
                threshold: None,
            }),
            llm_usage_running: Some(true),
            sync: Some(Ok(parse_sync_status(
                "T3 Claude auto              : http://127.0.0.1:8790/seat/cc9@agentik-os.com  (Claude auto (cc9))\n\
                 T3 rotor chain              : ['cc9', 'cc12', 'x']\n\
                 Hermes Claude profiles      : {'http://127.0.0.1:8790/anthropic/seat/cc9@agentik-os.com': 36}\n\
                 last applied                : cc9@agentik-os.com at 2026-12-06 17:01:10\n\
                 in sync\n",
            ))),
            t3: parse_t3_instances(
                r#"{"providerInstances":{
                  "claudeAgent":{"driver":"claudeAgent","displayName":"Claude auto (cc9)","enabled":true,
                    "environment":[{"name":"ANTHROPIC_BASE_URL","value":"http://127.0.0.1:8790/seat/cc9@agentik-os.com","sensitive":false},
                                   {"name":"ANTHROPIC_AUTH_TOKEN","value":"sk-secret","sensitive":true}]},
                  "claude-cc2":{"enabled":false,"environment":[{"name":"ANTHROPIC_BASE_URL","value":"http://127.0.0.1:8790/seat/cc2@agentik-os.com"}]},
                  "claude-cc3":{"enabled":true,"environment":[{"name":"ANTHROPIC_BASE_URL","value":"http://127.0.0.1:8790/seat/cc3@agentik-os.com"}]}
                }}"#,
            ),
            hermes: vec![
                ("alt-ads".into(), "seat cc9".into()),
                ("alt-qa".into(), "seat cc9".into()),
                ("main".into(), "nous".into()),
            ],
            ollama: Some(parse_ollama(
                r#"{"models":[{"name":"qwen-unlocked:latest","size":17000000000},{"name":"gpt-oss:20b","size":13000000000}]}"#,
            )),
            codex_logged_in: Some(true),
            tunnel_up: Some(true),
            installed: Installed {
                hermes: true,
                opencode: false,
                pi: false,
                openrouter_key: true,
            },
            process_routes: HashMap::new(),
            switch_cli: false,
        }
    }

    /// The merged fixture: cc9 signed in, x at the cap, cc5 to reconnect.
    pub fn snapshot() -> ProvidersSnapshot {
        merge(inputs(), None, &[])
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{PROBE, QUOTA, inputs};
    use super::*;

    fn probe(name: &str, family: ProviderFamily, system: &'static str) -> SessionProbe {
        SessionProbe {
            name: name.into(),
            rmux_session: name.into(),
            family,
            profile: None,
            system,
            live: true,
        }
    }

    fn row<'a>(snapshot: &'a ProvidersSnapshot, id: &str) -> &'a AccountRow {
        snapshot.account(id).unwrap_or_else(|| panic!("{id}"))
    }

    #[test]
    fn masking_covers_free_text_and_is_idempotent() {
        assert_eq!(mask_email("cc9@agentik-os.com"), "c***@agentik-os.com");
        let text = "SYNC cc7@agentik-os.com -> gareth.x@example.org: 3 file(s)";
        let masked = mask_text(text);
        assert_eq!(
            masked,
            "SYNC c***@agentik-os.com -> g***@example.org: 3 file(s)"
        );
        assert_eq!(mask_text(&masked), masked);
        assert_eq!(mask_text("no address @ here"), "no address @ here");
        assert_eq!(short_key("CC12@agentik-os.com"), "cc12");
        assert_eq!(short_key("gareth@agentik-os.com"), "g***@agentik-os.com");
        assert_eq!(short_key("cc9@gmail.com"), "c***@gmail.com");
    }

    #[test]
    fn parse_quota_feed_fixture_masks_labels_and_maps_windows() {
        let feed = parse_quota(QUOTA).unwrap();
        let cc9 = feed.get("claude-cc9").unwrap();
        assert_eq!(cc9.label, "cc9 · c***@agentik-os.com");
        assert_eq!((cc9.h5, cc9.week), (Some(40.0), Some(61.0)));
        assert!(cc9.reset_5h.is_some());
        assert_eq!(feed.get("codex").unwrap().week, Some(34.0));
        assert!(!format!("{feed:?}").contains("cc9@"));
        assert!(!format!("{feed:?}").contains("owner@"));
        assert_eq!(
            parse_quota_health(r#"{"ok":false,"mode":"seat-health"}"#),
            Some((false, Some("seat-health".into())))
        );
        assert!(parse_quota("not json").is_err());
    }

    #[test]
    fn parse_probe_json_week_is_max_of_weekly_all_seven_day_opus_and_5h_is_max_of_five_hour_session()
     {
        // The probe applies the rule on AGK (tests/test_agk_provider_probe.py);
        // the parser keeps its figures, clamps them and masks again.
        let probe = parse_probe(PROBE).unwrap();
        let x = &probe.accounts[0];
        assert_eq!((x.h5, x.week), (Some(95.0), Some(89.0)));
        assert_eq!(probe.active.as_deref(), Some("cc9"));
        // A folder name that is not a UUID never reaches a command.
        assert_eq!(probe.sessions.len(), 1);
        let leaky = PROBE.replace("x***@agentik-os.com", "x@agentik-os.com");
        assert_eq!(
            parse_probe(&leaky).unwrap().accounts[0].masked,
            "x***@agentik-os.com"
        );
        assert!(parse_probe(r#"{"version":2}"#).is_err());
        assert!(parse_probe("garbage").is_err());
    }

    #[test]
    fn merge_relay_llm_usage_quota_rows_by_short_key_and_flags_disagreement_over_5_points() {
        let snapshot = merge(inputs(), None, &[]);
        let cc9 = row(&snapshot, "claude:cc9");
        assert_eq!(
            cc9.readings
                .iter()
                .map(|reading| reading.source)
                .collect::<Vec<_>>(),
            [
                ReadingSource::Relay,
                ReadingSource::Quota,
                ReadingSource::LlmUsage
            ]
        );
        // relay 41 vs LLM Usage 58: shown; the quota feed (40) is within 5.
        assert_eq!(
            cc9.disagreement().map(|reading| reading.source),
            Some(ReadingSource::LlmUsage)
        );
        assert!(cc9.signed_in);
        assert_eq!(snapshot.accounts[0].id, "claude:cc9", "sign-in first");
        assert_eq!(cc9.llm_usage_id.as_deref(), Some("B-2"));
        assert!(cc9.in_rollover);
        // One row per short key across the three sources.
        let ids = snapshot
            .accounts
            .iter()
            .filter(|row| row.kind == AccountKind::Claude)
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            ids.iter().filter(|id| **id == "claude:cc9").count(),
            1,
            "{ids:?}"
        );
        assert!(ids.contains(&"claude:cc13"), "quota-only seat");
        assert!(ids.contains(&"claude:cc20"), "LLM Usage-only account");
        assert_eq!(row(&snapshot, "claude:cc20").owner, Owner::NotInPool);
        assert_eq!(
            cc9.used_by,
            ["OLED", "T3 auto", "Hermes 2", "Studio"].map(String::from)
        );
        assert_eq!(row(&snapshot, "claude:cc12").used_by[0], "rotor #2");
        // The OpenAI account of LLM Usage is not a Claude row.
        assert!(snapshot.account("claude:o***@agentik-os.com").is_none());
    }

    #[test]
    fn classify_state_ok_near_atcap_cooldown_token_expired_released_spare_off() {
        let snapshot = merge(inputs(), None, &[]);
        let state = |id: &str| row(&snapshot, id).state.clone();
        assert_eq!(state("claude:x"), AccountState::AtCap);
        assert_eq!(state("claude:cc9"), AccountState::SignedIn);
        assert_eq!(state("claude:cc12"), AccountState::Ok);
        assert_eq!(state("claude:cc4"), AccountState::Near);
        assert_eq!(state("claude:cc5"), AccountState::Reconnect);
        assert!(matches!(state("claude:cc7"), AccountState::Cooling(_)));
        assert_eq!(state("claude:cc2"), AccountState::Unknown);
        assert_eq!(row(&snapshot, "claude:x").owner, Owner::Reserved);
        assert_eq!(
            row(&snapshot, "claude:cc7").owner,
            Owner::Role("missions".into())
        );
        assert_eq!(row(&snapshot, "claude:cc2").owner, Owner::Spare);
        assert_eq!(AccountState::AtCap.tone(), Tone::Danger);
        assert_eq!(AccountState::Near.tone(), Tone::Warn);
        assert_eq!(pct(Some(95.0)), "≥95");
        assert_eq!(pct(Some(41.4)), "41%");
        assert_eq!(pct(None), "—");
        // Released key outside any role.
        let mut probe = parse_probe(PROBE).unwrap();
        probe.roles.remove("missions");
        assert!(matches!(probe.owner("cc7"), Owner::Released { .. }));
        assert_eq!(probe.owner("cc99"), Owner::NotInPool);
        assert_eq!(
            classify(Some(50.0), None, false, Some(10.0), false, 20.0),
            AccountState::Ok,
            "an expired cooldown"
        );
        // A failed usage read with a good token is not a reconnect.
        assert_eq!(
            classify(Some(6.0), Some(true), true, None, false, 0.0),
            AccountState::UsageError
        );
        assert_eq!(
            classify(Some(6.0), None, true, None, false, 0.0),
            AccountState::Reconnect
        );
    }

    #[test]
    fn a_failed_source_keeps_previous_rows_marked_stale() {
        let first = merge(inputs(), None, &[]);
        let mut next = inputs();
        next.relay = Some(Err("timeout".into()));
        next.quota = Some(Err("down".into()));
        next.now += 30.0;
        let second = merge(next, Some(&first), &[]);
        assert!(second.relay_stale);
        let cc12 = row(&second, "claude:cc12");
        assert!(cc12.stale);
        assert_eq!(cc12.week(), Some(48.0));
        assert_eq!(cc12.owner, Owner::Role("missions".into()));
        assert!(
            second
                .sources
                .iter()
                .any(|source| source.id == "AGK relay" && source.note == "ssh failed (timeout)")
        );
        assert!(
            second
                .banners()
                .iter()
                .any(|banner| banner.contains("unreachable"))
        );
        assert!(
            second
                .banners()
                .iter()
                .any(|banner| banner.contains("quota feed down"))
        );
        // With nothing to keep, no stale rows.
        let mut lone = inputs();
        lone.relay = Some(Err("timeout".into()));
        lone.quota = None;
        let alone = merge(lone, None, &[]);
        assert!(!alone.relay_stale);
        assert!(alone.account("claude:cc12").is_none());
    }

    #[test]
    fn provider_pid_is_the_pane_process_itself_or_the_first_provider_below_it() {
        let comms = HashMap::from([
            (10, "/Users/u/.local/bin/claude".to_owned()),
            (20, "-zsh".to_owned()),
            (21, "/opt/homebrew/bin/git".to_owned()),
            (22, "2.1.9".to_owned()),
            (30, "/bin/zsh".to_owned()),
        ]);
        let children = HashMap::from([(20, vec![21, 22])]);
        // `claude` as the pane command: the pane pid is the provider.
        assert_eq!(provider_pid(10, &comms, &children), Some(10));
        // A shell that ran claude: the versioned binary below it.
        assert_eq!(provider_pid(20, &comms, &children), Some(22));
        // A bare shell: none.
        assert_eq!(provider_pid(30, &comms, &children), None);
    }

    #[test]
    fn route_from_env_extracts_only_anthropic_base_url_and_drops_the_rest() {
        let line = "/usr/local/bin/claude --resume OPENAI_API_KEY=sk-live-SECRET \
                    ANTHROPIC_BASE_URL=http://127.0.0.1:8790/seat/cc7@agentik-os.com \
                    ANTHROPIC_AUTH_TOKEN=sk-ant-SECRET HOME=/Users/x";
        let route = base_url_from_env(line).unwrap();
        assert_eq!(route, "seat cc7");
        assert!(!route.contains("SECRET"));
        assert_eq!(base_url_from_env("claude HOME=/Users/x"), None);
        assert_eq!(
            base_url_from_env("x ANTHROPIC_BASE_URL=http://127.0.0.1:8790/role/interactive"),
            Some("role interactive".into())
        );
        assert_eq!(
            route_label("http://127.0.0.1:8790/anthropic/seat/cc9@agentik-os.com"),
            "seat cc9"
        );
        assert_eq!(
            route_label("http://127.0.0.1:8790/anthropic"),
            "role hermes"
        );
        assert_eq!(
            route_label("https://inference-api.nousresearch.com/v1"),
            "nous"
        );
        let snapshot = merge(
            SourceInputs {
                process_routes: HashMap::from([("t3ish".into(), base_url_from_env(line))]),
                ..inputs()
            },
            None,
            &[probe("t3ish", ProviderFamily::Claude, "rmux")],
        );
        assert_eq!(snapshot.routes["t3ish"].cell(), "rmux · Claude · seat cc7");
        assert!(!format!("{snapshot:?}").contains("SECRET"));
    }

    #[test]
    fn plain_claude_without_base_url_maps_to_live_sign_in_with_follows_marker() {
        let sessions = [
            probe("zz-probe", ProviderFamily::Claude, "rmux"),
            probe("t3-thread", ProviderFamily::Claude, "T3"),
            probe("codex-fix", ProviderFamily::Codex, "rmux"),
            probe("term", ProviderFamily::Shell, "rmux"),
        ];
        let mut with_none = inputs();
        with_none.process_routes.insert("zz-probe".into(), None);
        let snapshot = merge(with_none, None, &sessions);
        assert_eq!(snapshot.routes["zz-probe"].cell(), "rmux · Claude · cc9*");
        assert_eq!(
            snapshot.routes["t3-thread"].cell(),
            "T3 · Claude · seat cc9"
        );
        assert_eq!(
            snapshot.routes["codex-fix"].cell(),
            "rmux · Codex · codex login"
        );
        assert_eq!(snapshot.routes["term"].cell(), "rmux · Terminal · —");
        // The seat counts the sessions on it.
        assert!(
            row(&snapshot, "claude:cc9")
                .used_by
                .contains(&"2 sessions".to_owned())
        );
        assert_eq!(row(&snapshot, "codex").used_by, ["1 session"]);
    }

    #[test]
    fn hermes_profile_base_url_and_unlock_ollama_map_to_the_right_account() {
        let mut ads = probe("alt-ads-1", ProviderFamily::Hermes, "rmux");
        ads.profile = Some("alt-ads".into());
        let main = probe("hermes-main", ProviderFamily::Hermes, "rmux");
        let unlock = probe("unlock-1", ProviderFamily::Unlock, "rmux");
        let snapshot = merge(inputs(), None, &[ads, main, unlock]);
        assert_eq!(snapshot.routes["alt-ads-1"].cell(), "Hermes · seat cc9");
        assert_eq!(snapshot.routes["hermes-main"].cell(), "Hermes · nous");
        assert_eq!(
            snapshot.routes["unlock-1"].cell(),
            "Hermes · Unlock Agent · local qwen-unlocked"
        );
        assert_eq!(
            hermes_base_url(
                "model:\n  base_url: \"http://127.0.0.1:8790/anthropic/seat/cc9@agentik-os.com\"\n  api_key: secret\n"
            ),
            Some("seat cc9".into())
        );
        let qwen = row(&snapshot, "local:qwen-unlocked");
        assert_eq!(qwen.used_by, ["Unlock · 1 session"]);
        assert_eq!(qwen.masked, "17 GB");
        // A Hermes consumer on a Studio seat is warned.
        let hermes = snapshot
            .consumers
            .iter()
            .find(|consumer| consumer.label.starts_with("Hermes 2"))
            .unwrap();
        assert_eq!(
            hermes.warn.as_deref(),
            Some("uses Studio role seat (hermes)")
        );
        let t3 = snapshot
            .consumers
            .iter()
            .find(|consumer| consumer.label == "T3 Claude auto")
            .unwrap();
        assert_eq!(t3.route, "seat cc9");
        assert!(
            snapshot
                .consumers
                .iter()
                .any(|consumer| consumer.label == "T3 seat instances 1"),
            "the disabled cc2 instance is skipped"
        );
    }

    #[test]
    fn llm_usage_settings_absent_means_auto_off() {
        assert_eq!(parse_llm_settings(None), (false, None));
        assert_eq!(parse_llm_settings(Some("[]")), (false, None));
        assert_eq!(
            parse_llm_settings(Some(
                r#"{"claudeRolloverEnabled":true,"claudeRolloverThreshold":90}"#
            )),
            (true, Some(90.0))
        );
        let snapshot = merge(inputs(), None, &[]);
        assert_eq!(snapshot.policy.auto_words(), "auto off (LLM Usage)");
        // Closed with the rollover off: still off, no "paused" banner.
        let mut closed = inputs();
        closed.llm_usage_running = Some(false);
        let snapshot = merge(closed.clone(), None, &[]);
        assert_eq!(snapshot.policy.auto_words(), "auto off (LLM Usage)");
        assert!(
            !snapshot
                .banners()
                .iter()
                .any(|banner| banner.contains("paused"))
        );
        // Closed with the rollover on: paused.
        closed.llm_usage.as_mut().unwrap().rollover = true;
        let snapshot = merge(closed, None, &[]);
        assert_eq!(
            snapshot.policy.auto_words(),
            "LLM Usage closed: auto-switch paused"
        );
        let mut on = inputs();
        on.llm_usage.as_mut().unwrap().rollover = true;
        assert_eq!(
            merge(on, None, &[]).policy.auto_words(),
            "auto 85/95 on (LLM Usage)"
        );
    }

    #[test]
    fn sync_status_parses_masked_and_flags_drift() {
        let sync = parse_sync_status(
            "LLM Usage / terminal sign-in : cc9@agentik-os.com\nOUT OF SYNC: /Users/x/a.json, /Users/x/b.yaml\n",
        );
        assert!(!sync.in_sync);
        assert_eq!(sync.drift, 2);
        let snapshot = merge(inputs(), None, &[]);
        let sync = snapshot.policy.sync.as_ref().unwrap();
        assert!(sync.in_sync);
        assert_eq!(sync.chain, ["cc9", "cc12", "x"]);
        assert_eq!(sync.hermes, [("seat cc9".to_owned(), 36)]);
        assert_eq!(
            sync.last_applied.as_deref(),
            Some("c***@agentik-os.com at 2026-12-06 17:01:10")
        );
        assert_eq!(snapshot.policy.sync_words(), "sync ok");
    }

    #[test]
    fn tunnel_check_is_tcp_connect_only_and_never_sends_http_to_8790() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut buffer = Vec::new();
            let _ = stream.read_to_end(&mut buffer);
            buffer
        });
        assert!(tunnel_check(port, Duration::from_secs(1)));
        assert!(server.join().unwrap().is_empty(), "no byte was sent");
        // A port nothing listens on (tcpmux, never bound here) is down.
        assert!(!tunnel_check(1, Duration::from_millis(300)));
    }

    #[test]
    fn http_get_reads_a_local_answer_and_refuses_redirects() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for answer in [
                "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":true}",
                "HTTP/1.0 302 Found\r\nLocation: http://example.com/\r\n\r\n",
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut chunk = [0u8; 256];
                while !request.ends_with(b"\r\n\r\n") {
                    let read = stream.read(&mut chunk).unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..read]);
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                assert!(request.starts_with("GET /health HTTP/1.0\r\n"), "{request}");
                assert!(!request.to_ascii_lowercase().contains("authorization"));
                stream.write_all(answer.as_bytes()).unwrap();
            }
        });
        assert_eq!(
            http_get(port, "/health", Duration::from_secs(2)).unwrap(),
            "{\"ok\":true}"
        );
        assert_eq!(
            http_get(port, "/health", Duration::from_secs(2)).unwrap_err(),
            "status 302"
        );
        server.join().unwrap();
    }

    #[test]
    fn provider_command_builder_is_a_closed_whitelist() {
        let home = Path::new("/Users/test");
        let add = ProviderCommand::ClaudeAdd {
            email: "CC13@agentik-os.com".into(),
        }
        .argv(home)
        .unwrap();
        assert_eq!(
            add,
            [
                "ssh",
                "-t",
                "agk-shell",
                "BROWSER=/usr/bin/true ~/.local/bin/claude-add-account cc13@agentik-os.com cc13"
            ]
        );
        assert_eq!(
            shell_line(&add),
            "ssh -t agk-shell 'BROWSER=/usr/bin/true ~/.local/bin/claude-add-account cc13@agentik-os.com cc13'"
        );
        for refused in [
            "someone@gmail.com",
            "cc13@agentik-os.com.evil.io",
            "cc13;rm -rf ~@agentik-os.com",
            "cc13 @agentik-os.com",
            "$(id)@agentik-os.com",
            "@agentik-os.com",
            "gareth.long@agentik-os.com",
        ] {
            assert!(
                ProviderCommand::ClaudeAdd {
                    email: refused.into()
                }
                .argv(home)
                .is_err(),
                "{refused}"
            );
        }
        let reconnect = ProviderCommand::ClaudeReconnect {
            short: "cc5".into(),
            uuid: "0E5A1C2B-1111-4222-8333-944455556666".into(),
        }
        .argv(home)
        .unwrap();
        assert_eq!(
            reconnect[3],
            "CLAA_UUID=0E5A1C2B-1111-4222-8333-944455556666 BROWSER=/usr/bin/true ~/.local/bin/claude-add-account cc5@agentik-os.com cc5"
        );
        assert!(
            ProviderCommand::ClaudeReconnect {
                short: "cc5".into(),
                uuid: "../../etc".into()
            }
            .argv(home)
            .is_err()
        );
        assert!(
            ProviderCommand::ClaudeReconnect {
                short: "cc5 x".into(),
                uuid: "0E5A1C2B-1111-4222-8333-944455556666".into()
            }
            .argv(home)
            .is_err()
        );
        assert_eq!(
            ProviderCommand::CodexLogin.argv(home).unwrap(),
            ["codex", "login"]
        );
        assert_eq!(
            ProviderCommand::CodexLogout.argv(home).unwrap(),
            ["codex", "logout"]
        );
        assert_eq!(
            ProviderCommand::OpenLlmUsage.argv(home).unwrap(),
            ["/usr/bin/open", "-a", "LLM Usage"]
        );
        let switch = ProviderCommand::SwitchClaude {
            account_id: "B-2".into(),
        }
        .argv(home)
        .unwrap();
        assert_eq!(
            switch,
            [
                "/Users/test/Applications/LLM Usage.app/Contents/MacOS/LLM Usage",
                "--switch-claude",
                "B-2"
            ]
        );
        assert!(
            ProviderCommand::SwitchClaude {
                account_id: "B-2; rm".into()
            }
            .argv(home)
            .is_err()
        );
        assert_eq!(
            sync_force_argv(home),
            [
                "/usr/bin/python3",
                "/Users/test/.local/bin/agk-provider-sync",
                "--force"
            ]
        );
        // No reachable command names claude-rollover or a mutating sync.
        let every = [
            ProviderCommand::ClaudeAdd {
                email: "cc13@agentik-os.com".into(),
            },
            ProviderCommand::ClaudeReconnect {
                short: "cc5".into(),
                uuid: "0E5A1C2B-1111-4222-8333-944455556666".into(),
            },
            ProviderCommand::CodexLogin,
            ProviderCommand::CodexLogout,
            ProviderCommand::OpenLlmUsage,
            ProviderCommand::SwitchClaude {
                account_id: "B-2".into(),
            },
        ];
        for command in every {
            let line = command.argv(home).unwrap().join(" ");
            assert!(!line.contains("claude-rollover"), "{line}");
            assert!(!line.contains("agk-provider-sync"), "{line}");
        }
        assert_eq!(
            ProviderCommand::ClaudeAdd {
                email: "cc13@agentik-os.com".into()
            }
            .session_name(),
            "add-cc13"
        );
    }

    #[test]
    fn switch_then_sync_runs_agk_provider_sync_force_only_after_switch_exit_0() {
        use std::cell::RefCell;
        let home = Path::new("/Users/test");
        let calls = RefCell::new(Vec::new());
        let ok = |argv: &[String]| {
            calls.borrow_mut().push(argv.to_vec());
            Ok(0)
        };
        assert!(switch_then_sync("B-2", home, &ok).is_ok());
        assert_eq!(calls.borrow().len(), 2);
        assert_eq!(calls.borrow()[1], sync_force_argv(home));
        calls.borrow_mut().clear();
        let refused = |argv: &[String]| {
            calls.borrow_mut().push(argv.to_vec());
            Ok(3)
        };
        assert_eq!(
            switch_then_sync("B-2", home, &refused).unwrap_err(),
            "LLM Usage refused the switch (exit 3)"
        );
        assert_eq!(calls.borrow().len(), 1, "no sync after a refused switch");
        // The gate: no LLM Usage binary names --switch-claude here.
        assert!(!switch_cli_available(Path::new("/nonexistent/LLM Usage")));
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("LLM Usage");
        std::fs::write(&fake, b"\0\0usage: --switch-claude <id>\0").unwrap();
        assert!(switch_cli_available(&fake));
    }

    #[test]
    fn disconnect_use_and_reconnect_rules() {
        let snapshot = merge(inputs(), None, &[]);
        let policy = &snapshot.policy;
        assert!(disconnect(row(&snapshot, "claude:x")).is_err());
        assert!(disconnect(row(&snapshot, "claude:cc9")).is_err());
        assert_eq!(
            disconnect(row(&snapshot, "claude:cc12")),
            Ok(ProviderAction::Disconnect {
                short: "cc12".into()
            })
        );
        let refused = use_on_oled(row(&snapshot, "claude:cc12"), policy).unwrap_err();
        assert!(refused.contains("Studio seat (role missions)"), "{refused}");
        assert!(use_on_oled(row(&snapshot, "claude:cc9"), policy).is_err());
        assert_eq!(
            use_on_oled(row(&snapshot, "claude:cc20"), policy),
            Ok(ProviderAction::Run(ProviderCommand::OpenLlmUsage))
        );
        let mut switching = policy.clone();
        switching.switch_cli = true;
        assert_eq!(
            use_on_oled(row(&snapshot, "claude:cc20"), &switching),
            Ok(ProviderAction::Run(ProviderCommand::SwitchClaude {
                account_id: "C-3".into()
            }))
        );
        assert!(matches!(
            reconnect(row(&snapshot, "claude:cc5")),
            Ok(ProviderAction::Session(
                ProviderCommand::ClaudeReconnect { .. }
            ))
        ));
        assert!(reconnect(row(&snapshot, "claude:cc4")).is_err());
        let sheet = sheet(row(&snapshot, "claude:cc5"), policy);
        assert_eq!(sheet[0].label, "Reconnect on AGK (claude-add-account)");
        assert!(sheet.iter().any(|item| item.reason.is_some()));
        assert_eq!(sheet.last().unwrap().label, "Copy short id");
    }
}
