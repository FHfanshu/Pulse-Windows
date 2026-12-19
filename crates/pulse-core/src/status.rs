// Ported from upstream Providers/Status/ServiceStatus.swift.
//! What a provider's own status page says about its service: each component's state now, the
//! page's own uptime figure, and its last ninety or so days, one bar a day as the page draws them.
//!
//! **Nothing here is Pulse's figure.** The uptime percentage is the page's, passed through and
//! never computed; a missing one is not shown. Claude's bars are the colours the page drew.
//! OpenAI's are the worst impact the feed lists on each local day. A page that can't be read is
//! no reading, never "all clear".

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{DateTime, Days, NaiveDate, SecondsFormat, TimeZone, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::spend::Calendar;
#[cfg(test)]
use crate::provider::Provider;

mod catalogue;
mod provider_feeds;
pub use catalogue::{FeedKind, StatusPage};

/// How often a status page is asked: by the outage check while its switch is on, and by a pane
/// while it is open. Status pages are written by people, minutes into an incident; asking more
/// often learns nothing sooner and only loads someone else's server.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(300);

/// Raw values are what the outage memory writes to disk; don't rename them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Operational,
    Degraded,
    PartialOutage,
    FullOutage,
    Maintenance,
    /// A value this build doesn't know. Shown as unrecognised, never as operational.
    Unrecognised,
}

impl State {
    /// What a notification is about: the service is failing. Maintenance is planned, and a value
    /// Pulse can't read is not a witnessed outage.
    pub fn is_outage(self) -> bool {
        matches!(self, State::Degraded | State::PartialOutage | State::FullOutage)
    }

    pub fn from_feed(value: &str) -> State {
        let word: String = value.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect();
        match word.as_str() {
            "operational" => State::Operational,
            "degradedperformance" | "degraded" => State::Degraded,
            "partialoutage" => State::PartialOutage,
            "fulloutage" | "majoroutage" | "outage" => State::FullOutage,
            "undermaintenance" | "maintenance" => State::Maintenance,
            _ => State::Unrecognised,
        }
    }

    /// What the pane and a notification call it: the localization key (upstream's English).
    pub fn title(self) -> &'static str {
        match self {
            State::Operational => "Operational",
            State::Degraded => "Degraded performance",
            State::PartialOutage => "Partial outage",
            State::FullOutage => "Full outage",
            State::Maintenance => "Under maintenance",
            State::Unrecognised => "Unrecognised status",
        }
    }

    /// For picking a day's worst, and telling worse from better.
    pub fn severity(self) -> u8 {
        match self {
            State::Operational => 0,
            State::Maintenance => 1,
            State::Unrecognised => 2,
            State::Degraded => 3,
            State::PartialOutage => 4,
            State::FullOutage => 5,
        }
    }
}

/// One day of a component's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Day {
    /// The calendar day as the page counts it: this PC's for OpenAI and DeepSeek, the page's own
    /// for Claude.
    pub date: NaiveDate,
    /// The worst the page recorded that day; `None` before it kept any record of the component.
    pub state: Option<State>,
    /// The colour the page drew, where it says: status.claude.com grades a day by how long it was
    /// out, which a state alone can't. 0xRRGGBB.
    pub rgb: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Component {
    pub id: String,
    /// The page's own name ("CLI", "Claude API (api.anthropic.com)"), shown as written, like a
    /// model name.
    pub name: String,
    pub state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Oldest first. Empty when the history couldn't be read; the current state still stands.
    pub days: Vec<Day>,
    /// The page's figure for the period, in percent.
    pub uptime: Option<f64>,
    /// If the history uses subday bars, the UTC start of the first bar and their uniform length.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slots: Option<SlotRange>,
}

impl Component {
    pub fn new(id: impl Into<String>, name: impl Into<String>, state: State) -> Self {
        Self { id: id.into(), name: name.into(), state, group: None, days: Vec::new(), uptime: None, slots: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotRange {
    pub start: DateTime<Utc>,
    pub hours: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceStatus {
    pub page: StatusPage,
    pub components: Vec<Component>,
}

// ---------------------------------------------------------------------------
// Days
// ---------------------------------------------------------------------------

/// One local calendar day: its date and the instants it starts and ends at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayRange {
    pub date: NaiveDate,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

/// The last `count` calendar days, oldest first, today last.
pub fn calendar_days(now: DateTime<Utc>, count: usize, calendar: &Calendar) -> Vec<DayRange> {
    let today = calendar.date(now);
    (0..count)
        .rev()
        .filter_map(|back| {
            let date = today.checked_sub_days(Days::new(back as u64))?;
            let next = date.checked_add_days(Days::new(1))?;
            Some(DayRange { date, start: calendar.midnight(date), end: calendar.midnight(next) })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Reading the feeds
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ReadFailure {
    Http { code: u16 },
    Timeout,
    Network,
    Empty,
}

impl From<reqwest::Error> for ReadFailure {
    fn from(error: reqwest::Error) -> Self {
        if error.is_timeout() { Self::Timeout } else { Self::Network }
    }
}

async fn fetch(http: &reqwest::Client, url: reqwest::Url, accept: &str) -> Result<Vec<u8>, ReadFailure> {
    let response = http
        .get(url)
        .header(reqwest::header::ACCEPT, accept)
        .timeout(Duration::from_secs(15))
        .send()
        .await?;
    if response.status().as_u16() != 200 {
        return Err(ReadFailure::Http { code: response.status().as_u16() });
    }
    Ok(response.bytes().await?.to_vec())
}

async fn fetch_json(http: &reqwest::Client, url: reqwest::Url) -> Result<Vec<u8>, ReadFailure> {
    fetch(http, url, "application/json").await
}

fn endpoint(page: StatusPage, suffix: &str) -> reqwest::Url {
    reqwest::Url::parse(&format!("{}/{suffix}", page.address())).expect("fixed status endpoint")
}

fn incident_endpoint(page: StatusPage) -> reqwest::Url {
    endpoint(page, &format!("proxy/{}", page.host()))
}

/// The page's components with their history, or `None` when its current state couldn't be read.
pub async fn read(page: StatusPage, http: &reqwest::Client, now: DateTime<Utc>, calendar: &Calendar) -> Option<ServiceStatus> {
    read_with_failure(page, http, now, calendar).await.ok()
}

/// The state now and nothing else, limited to the provider's rows.
pub async fn current(page: StatusPage, http: &reqwest::Client, now: DateTime<Utc>) -> Option<Vec<Component>> {
    select(page, current_feed(page, http, now).await?).ok()
}

/// One request for the outage check, shared by providers on the same address.
pub async fn current_feed(page: StatusPage, http: &reqwest::Client, now: DateTime<Utc>) -> Option<Vec<Component>> {
    match page.feed() {
        FeedKind::Statuspage => statuspage_components(&fetch_json(http, endpoint(page, "api/v2/summary.json")).await.ok()?),
        FeedKind::IncidentIo => incident_io_summary(&fetch_json(http, incident_endpoint(page)).await.ok()?).map(|(components, _)| components),
        _ => read_provider_feed(page, http, now, None).await.ok(),
    }
}

fn select(page: StatusPage, mut components: Vec<Component>) -> Result<Vec<Component>, ReadFailure> {
    components.retain(|component| page.shows(component));
    if components.is_empty() { Err(ReadFailure::Empty) } else { Ok(components) }
}

async fn read_with_failure(page: StatusPage, http: &reqwest::Client, now: DateTime<Utc>, calendar: &Calendar) -> Result<ServiceStatus, ReadFailure> {
    let components = match page.feed() {
        FeedKind::Statuspage => {
            let summary = fetch_json(http, endpoint(page, "api/v2/summary.json")).await?;
            let mut components = select(page, statuspage_components(&summary).ok_or(ReadFailure::Empty)?)?;
            for batch in components.chunks_mut(60) {
                let ids = batch.iter().map(|c| c.id.as_str()).collect::<Vec<_>>().join(",");
                let mut url = endpoint(page, "uptime_showcase");
                url.query_pairs_mut().append_pair("components", &ids);
                if let Ok(showcase) = fetch_json(http, url).await {
                    let updated = statuspage_history(&showcase, batch.to_vec());
                    for (component, updated) in batch.iter_mut().zip(updated) {
                        *component = updated;
                    }
                }
            }
            components
        }
        FeedKind::IncidentIo => {
            let days = calendar_days(now, page.day_count(), calendar);
            let (first, last) = days.first().zip(days.last()).ok_or(ReadFailure::Empty)?;
            let mut url = incident_endpoint(page);
            url.path_segments_mut().expect("HTTPS status endpoint").push("component_impacts");
            let stamp = |at: DateTime<Utc>| at.to_rfc3339_opts(SecondsFormat::Millis, true);
            url.query_pairs_mut().append_pair("start_at", &stamp(first.start)).append_pair("end_at", &stamp(last.end));
            let (summary, impacts) = tokio::join!(fetch_json(http, incident_endpoint(page)), fetch_json(http, url));
            let (components, shows_uptime) = incident_io_summary(&summary?).ok_or(ReadFailure::Empty)?;
            let mut components = select(page, components)?;
            if let Ok(impacts) = impacts {
                components = incident_io_history(&impacts, &days, now, components);
            }
            if !shows_uptime {
                components.iter_mut().for_each(|component| component.uptime = None);
            }
            components
        }
        _ => select(page, read_provider_feed(page, http, now, Some(calendar)).await?)?,
    };
    Ok(ServiceStatus { page, components })
}

async fn read_provider_feed(page: StatusPage, http: &reqwest::Client, now: DateTime<Utc>, calendar: Option<&Calendar>) -> Result<Vec<Component>, ReadFailure> {
    let days = || calendar.map(|calendar| calendar_days(now, page.day_count(), calendar));
    let components = match page.feed() {
        FeedKind::Flashcat => flashcat(&fetch(http, endpoint(page, ""), "text/html").await?, now, days().as_deref()),
        FeedKind::OpenCode => provider_feeds::open_code(&fetch_json(http, endpoint(page, "api/status")).await?, now, calendar),
        FeedKind::GoogleCloud => provider_feeds::gemini(&fetch_json(http, endpoint(page, "incidents.json")).await?, now, days().as_deref()),
        _ => None,
    };
    components.ok_or(ReadFailure::Empty)
}

// MARK: - JSON helpers

/// A list read entry by entry: one the page shapes differently, a null name on some unrelated
/// component, is skipped rather than taking every other component, and so the whole pane and every
/// alert, with it. A missing list is empty.
fn lenient<T>(list: Option<&Value>, read: impl Fn(&Value) -> Option<T>) -> Vec<T> {
    list.and_then(Value::as_array).map(|items| items.iter().filter_map(read).collect()).unwrap_or_default()
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_string)
}

fn timestamp(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text).ok().map(|d| d.with_timezone(&Utc))
}

fn seconds(value: f64) -> Option<DateTime<Utc>> {
    Utc.timestamp_millis_opt((value * 1000.0) as i64).single()
}

// MARK: - Shared history model (incident.io and Flashcat)

/// One stretch of a component not being operational; no end while it lasts.
#[derive(Debug, Clone)]
pub struct Impact {
    pub component_id: String,
    pub start: DateTime<Utc>,
    pub end: Option<DateTime<Utc>>,
    pub state: State,
}

/// Each component's days and uptime from its impacts: a day takes the worst impact that overlaps
/// it, and a day that ended before the page had data for the component has none.
pub fn applying_history(
    impacts: &[Impact],
    since: &HashMap<String, DateTime<Utc>>,
    uptimes: &HashMap<String, f64>,
    days: &[DayRange],
    now: DateTime<Utc>,
    components: Vec<Component>,
) -> Vec<Component> {
    components
        .into_iter()
        .map(|mut component| {
            let spans: Vec<(DateTime<Utc>, DateTime<Utc>, State)> = impacts
                .iter()
                .filter(|i| i.component_id == component.id)
                .filter_map(|i| {
                    let end = i.end.unwrap_or(now);
                    (end > i.start).then_some((i.start, end, i.state))
                })
                .collect();
            let started = since.get(&component.id).copied();

            component.days = days
                .iter()
                .map(|day| {
                    if started.is_some_and(|s| day.end <= s) {
                        return Day { date: day.date, state: None, rgb: None };
                    }
                    let worst = spans
                        .iter()
                        .filter(|(start, end, _)| *start < day.end && *end > day.start)
                        .map(|(_, _, state)| *state)
                        .max_by_key(|s| s.severity());
                    Day { date: day.date, state: Some(worst.unwrap_or(State::Operational)), rgb: None }
                })
                .collect();
            component.uptime = uptimes.get(&component.id).copied();
            component
        })
        .collect()
}

// MARK: - incident.io (status.openai.com)

/// The named group's visible components, each with its state now. `None` when the feed doesn't
/// parse or has no such group, or the group shows nothing.
pub fn incident_io_components(data: &[u8], group_name: &str) -> Option<Vec<Component>> {
    let (mut components, _) = incident_io_summary(data)?;
    components.retain(|component| component.group.as_deref() == Some(group_name));
    (!components.is_empty()).then_some(components)
}

fn incident_io_summary(data: &[u8]) -> Option<(Vec<Component>, bool)> {
    let feed: Value = serde_json::from_slice(data).ok()?;
    let summary = feed.get("summary")?;
    let structure = summary.get("structure")?;
    let mut affected = HashMap::new();
    if summary.get("affected_components").is_some_and(|value| !value.is_null() && !value.is_array()) {
        return None;
    }
    for (id, state) in lenient(summary.get("affected_components"), |row| {
        Some((text(row, "component_id")?, row.get("status").and_then(Value::as_str).map_or(State::Unrecognised, State::from_feed)))
    }) {
        affected.entry(id).or_insert(state);
    }
    let hidden = |row: &Value| row.get("hidden").and_then(Value::as_bool) == Some(true);
    let member = |row: &Value, group| {
        if hidden(row) { return None; }
        let id = text(row, "component_id")?;
        let state = affected.get(&id).copied().unwrap_or(State::Operational);
        let mut component = Component::new(id, text(row, "name")?, state);
        component.group = group;
        Some(component)
    };
    let mut components = Vec::new();
    for item in structure.get("items")?.as_array()? {
        if let Some(group) = item.get("group").filter(|g| g.is_object()) {
            if hidden(group) { continue; }
            let Some(name) = text(group, "name") else { continue };
            components.extend(lenient(group.get("components"), |row| member(row, Some(name.clone()))));
        } else if let Some(row) = item.get("component").and_then(|row| member(row, None)) {
            components.push(row);
        }
    }
    let shows_uptime = summary.get("display_uptime_mode").and_then(Value::as_str) != Some("chart_only");
    (!components.is_empty()).then_some((components, shows_uptime))
}

/// Each component's days and uptime from the impacts feed: a day takes the worst impact that
/// overlaps it, and a day that ended before the page had data for the component has none.
pub fn incident_io_history(data: &[u8], days: &[DayRange], now: DateTime<Utc>, components: Vec<Component>) -> Vec<Component> {
    let Ok(feed) = serde_json::from_slice::<Value>(data) else { return components };
    if !feed.get("component_impacts").is_some_and(Value::is_array) {
        return components;
    }
    let impacts = lenient(feed.get("component_impacts"), |i| {
        Some(Impact {
            component_id: text(i, "component_id")?,
            state: State::from_feed(&text(i, "status")?),
            start: timestamp(&text(i, "start_at")?)?,
            end: text(i, "end_at").as_deref().and_then(timestamp),
        })
    });
    let mut since = HashMap::new();
    let mut uptimes = HashMap::new();
    // A group's own figure comes in this list too, with a `status_page_component_group_id` and no
    // `component_id`: requiring one on every entry once lost the whole history.
    for record in lenient(feed.get("component_uptimes"), |u| {
        let uptime = match u.get("uptime")? {
            Value::String(s) => s.trim().parse::<f64>().ok(),
            Value::Number(n) => n.as_f64(),
            _ => None,
        };
        Some((text(u, "component_id"), uptime, text(u, "data_available_since").as_deref().and_then(timestamp)))
    }) {
        let (Some(id), uptime, available) = record else { continue };
        match available {
            Some(at) => since.insert(id.clone(), at),
            None => since.remove(&id),
        };
        match uptime {
            Some(value) => uptimes.insert(id, value),
            None => uptimes.remove(&id),
        };
    }
    applying_history(&impacts, &since, &uptimes, days, now, components)
}

// MARK: - Flashcat (status.deepseek.com)

/// Every component the page shows, in its order, with its state now and, given `days`, its days
/// and uptime. `None` when the page's data can't be found, or it shows nothing.
///
/// **Read out of the page**, because Flashcat's API needs an account key. The page is a Next.js
/// app: its data travels in `self.__next_f.push([1,"..."])` chunks, which joined are lines of
/// `id:JSON`. Two carry an `initialData` object, the layout (`page`), and the impacts and
/// uptimes, and nothing else is read. A redesign that moves them is no reading, never "all clear".
pub fn flashcat(html: &[u8], now: DateTime<Utc>, days: Option<&[DayRange]>) -> Option<Vec<Component>> {
    let feed = flashcat_initial_data(&String::from_utf8_lossy(html))?;
    let page = feed.get("page").filter(|p| p.is_object())?;

    struct Placed {
        id: String,
        name: String,
        section: Option<String>,
        status: Option<String>,
        order: Option<i64>,
        hidden: bool,
    }
    let placed = lenient(page.get("components"), |c| {
        Some(Placed {
            id: text(c, "component_id")?,
            name: text(c, "name")?,
            section: text(c, "section_id"),
            status: text(c, "status"),
            order: c.get("order_id").and_then(Value::as_i64),
            hidden: c.get("hide_all").and_then(Value::as_bool) == Some(true),
        })
    });
    let sections = lenient(page.get("sections"), |s| {
        Some((text(s, "section_id")?, s.get("order_id").and_then(Value::as_i64), s.get("hide_all").and_then(Value::as_bool) == Some(true)))
    });

    let impacts = lenient(feed.get("component_impacts"), |i| {
        Some(Impact {
            component_id: text(i, "component_id")?,
            state: State::from_feed(&text(i, "status")?),
            start: seconds(i.get("start_at_seconds")?.as_f64()?)?,
            end: i.get("end_at_seconds").and_then(Value::as_f64).and_then(seconds),
        })
    });

    // Top level: components outside any section, and sections, by order; a section opens into its
    // own components, by order. The section's own row is an aggregate and isn't drawn, as with
    // OpenAI's groups.
    let visible: Vec<&Placed> = placed.iter().filter(|c| !c.hidden).collect();
    let order = |value: Option<i64>| value.unwrap_or(i64::MAX);
    let mut groups: Vec<(i64, Vec<&Placed>)> = visible
        .iter()
        .filter(|c| c.section.as_deref().unwrap_or("").is_empty())
        .map(|c| (order(c.order), vec![*c]))
        .collect();
    for (section_id, section_order, hidden) in &sections {
        if *hidden {
            continue;
        }
        let mut members: Vec<&Placed> = visible.iter().filter(|c| c.section.as_deref() == Some(section_id)).copied().collect();
        members.sort_by_key(|c| order(c.order));
        groups.push((order(*section_order), members));
    }
    groups.sort_by_key(|(o, _)| *o);

    let components: Vec<Component> = groups
        .into_iter()
        .flat_map(|(_, members)| members)
        .map(|c| {
            // The page's own word when it gives one; otherwise whatever impact is still open;
            // otherwise operational.
            let open = impacts
                .iter()
                .filter(|i| i.component_id == c.id && i.start <= now && i.end.is_none_or(|e| e > now))
                .map(|i| i.state)
                .max_by_key(|s| s.severity());
            let stated = c.status.as_deref().filter(|s| !s.is_empty()).map(State::from_feed);
            Component::new(c.id.clone(), c.name.clone(), stated.or(open).unwrap_or(State::Operational))
        })
        .collect();
    if components.is_empty() {
        return None;
    }
    let Some(days) = days else { return Some(components) };

    let mut since = HashMap::new();
    let mut uptimes = HashMap::new();
    for record in lenient(feed.get("component_uptimes"), |u| {
        Some((text(u, "component_id"), u.get("uptime").and_then(Value::as_f64), u.get("available_since_seconds").and_then(Value::as_f64)))
    }) {
        let (Some(id), uptime, available) = record else { continue };
        match available.and_then(seconds) {
            Some(at) => since.insert(id.clone(), at),
            None => since.remove(&id),
        };
        match uptime {
            Some(value) => uptimes.insert(id, value),
            None => uptimes.remove(&id),
        };
    }
    Some(applying_history(&impacts, &since, &uptimes, days, now, components))
}

/// The page's `initialData` objects, merged into one JSON object; `None` without the layout.
pub fn flashcat_initial_data(html: &str) -> Option<Value> {
    let push = Regex::new(r#"self\.__next_f\.push\(\[1,("(?:[^"\\]|\\.)*")\]\)"#).ok()?;
    let flight: String = push
        .captures_iter(html)
        .filter_map(|c| serde_json::from_str::<String>(c.get(1)?.as_str()).ok())
        .collect();

    let mut merged = serde_json::Map::new();
    for line in flight.split('\n').filter(|l| l.contains("\"initialData\"")) {
        let Some((_, rest)) = line.split_once(':') else { continue };
        let Ok(record) = serde_json::from_str::<Value>(rest) else { continue };
        collect_initial_data(&record, &mut merged);
    }
    merged.contains_key("page").then_some(Value::Object(merged))
}

fn collect_initial_data(node: &Value, merged: &mut serde_json::Map<String, Value>) {
    match node {
        Value::Object(object) => {
            if let Some(Value::Object(data)) = object.get("initialData") {
                for (key, value) in data {
                    merged.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }
            object.values().for_each(|v| collect_initial_data(v, merged));
        }
        Value::Array(items) => items.iter().for_each(|v| collect_initial_data(v, merged)),
        _ => {}
    }
}

// MARK: - Statuspage (status.claude.com)

/// Every component the page shows, in its order, each with its state now: groups' own rows left
/// out, and one marked to show only when degraded left out while it isn't. `None` when the page
/// shows none.
pub fn statuspage_components(data: &[u8]) -> Option<Vec<Component>> {
    let summary: Value = serde_json::from_slice(data).ok()?;
    let mut listed = lenient(summary.get("components"), |c| {
        Some((
            text(c, "id")?,
            text(c, "name")?,
            text(c, "status")?,
            c.get("position").and_then(Value::as_i64),
            c.get("group").and_then(Value::as_bool) == Some(true),
            c.get("only_show_if_degraded").and_then(Value::as_bool) == Some(true),
            text(c, "group_id"),
        ))
    });
    listed.retain(|(_, _, status, _, group, only_degraded, _)| !group && (!only_degraded || State::from_feed(status) != State::Operational));
    listed.sort_by_key(|(_, _, _, position, ..)| position.unwrap_or(i64::MAX));
    let components: Vec<Component> = listed.into_iter().map(|(id, name, status, _, _, _, group)| {
        let mut component = Component::new(id, name, State::from_feed(&status));
        component.group = group;
        component
    }).collect();
    (!components.is_empty()).then_some(components)
}

/// Each component's days, colours and uptime from the uptime showcase, the feed status.claude.com
/// draws its bars from.
pub fn statuspage_history(data: &[u8], components: Vec<Component>) -> Vec<Component> {
    let Ok(showcase) = serde_json::from_slice::<Value>(data) else { return components };
    let Some(timelines) = showcase.get("timelines").and_then(Value::as_object) else { return components };
    let bars = showcase.get("components").and_then(Value::as_object);
    let values = showcase.get("values");

    components
        .into_iter()
        .map(|mut component| {
            let Some(timeline) = timelines.get(&component.id).filter(|t| t.get("days").is_some_and(Value::is_array)) else {
                return component;
            };
            let started = timeline.get("component").and_then(|c| text(c, "startDate"));

            let mut days: Vec<Day> = lenient(timeline.get("days"), |day| {
                let label = text(day, "date")?;
                let parts: Vec<u32> = label.split('-').filter_map(|p| p.parse().ok()).collect();
                let [year, month, date] = parts[..] else { return None };
                let date = NaiveDate::from_ymd_opt(year as i32, month, date)?;
                // Same-format dates compare as text.
                if started.as_deref().is_some_and(|s| label.as_str() < s) {
                    return Some(Day { date, state: None, rgb: None });
                }
                let outage = |key: &str| day.get("outages").and_then(|o| o.get(key)).and_then(Value::as_i64).unwrap_or(0);
                let state = if outage("m") > 0 {
                    State::FullOutage
                } else if outage("p") > 0 {
                    State::PartialOutage
                } else {
                    State::Operational
                };
                Some(Day { date, state: Some(state), rgb: None })
            });
            // The page's own colours, only when there is one for every day: a partial list can't
            // be lined up with the days safely.
            let colours = bars.and_then(|b| b.get(&component.id)).and_then(Value::as_str).map(bar_colours).unwrap_or_default();
            if colours.len() == days.len() {
                for (day, rgb) in days.iter_mut().zip(colours) {
                    day.rgb = Some(rgb);
                }
            }
            component.days = days;
            component.uptime = values
                .and_then(Value::as_array)
                .and_then(|list| list.iter().find(|v| text(v, "component").as_deref() == Some(&component.id)))
                .and_then(|v| v.get("ninety"))
                .and_then(Value::as_f64);
            component
        })
        .collect()
}

/// The `fill` of each `uptime-day` bar in the page's SVG, in order.
pub fn bar_colours(html: &str) -> Vec<u32> {
    let (Ok(tag), Ok(fill)) = (Regex::new(r"<rect\b[^>]*>"), Regex::new(r##"fill="#([0-9a-fA-F]{6})""##)) else {
        return Vec::new();
    };
    tag.find_iter(html)
        .filter_map(|rect| {
            let rect = rect.as_str();
            if !rect.contains("uptime-day") {
                return None;
            }
            u32::from_str_radix(fill.captures(rect)?.get(1)?.as_str(), 16).ok()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// A small cache in front of the pages
// ---------------------------------------------------------------------------

/// A page read is kept this long, so reopening a pane (or a second window) does not ask someone
/// else's server again within the minute.
const FRESH_FOR: Duration = Duration::from_secs(60);
/// A failed read is kept for less, so a pane that opens a moment later tries again.
const FAILED_FOR: Duration = Duration::from_secs(15);

/// Full reads of the status pages, kept briefly.
#[derive(Default)]
pub struct StatusCache {
    kept: Mutex<BTreeMap<StatusPage, (Instant, Result<ServiceStatus, ReadFailure>)>>,
}

impl StatusCache {
    fn lookup(&self, page: StatusPage) -> Option<Result<ServiceStatus, ReadFailure>> {
        let kept = self.kept.lock().ok()?;
        let (at, status) = kept.get(&page)?;
        let fresh = if status.is_ok() { FRESH_FOR } else { FAILED_FOR };
        (at.elapsed() < fresh).then(|| status.clone())
    }

    /// The page's status, from the cache when a read is recent, else read now. `force` skips the
    /// cache (a Refresh button).
    pub async fn read(&self, page: StatusPage, http: &reqwest::Client, force: bool) -> Option<ServiceStatus> {
        self.read_with_failure(page, http, force).await.ok()
    }

    pub async fn read_with_failure(&self, page: StatusPage, http: &reqwest::Client, force: bool) -> Result<ServiceStatus, ReadFailure> {
        if !force {
            if let Some(kept) = self.lookup(page) {
                return kept;
            }
        }
        let status = read_with_failure(page, http, Utc::now(), &Calendar::local()).await;
        if let Ok(mut kept) = self.kept.lock() {
            kept.insert(page, (Instant::now(), status.clone()));
        }
        status
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod port_tests;
