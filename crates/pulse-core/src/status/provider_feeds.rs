// OpenCode and Gemini Code Assist use their own upstream-tested status feeds.
use super::*;

pub(super) fn open_code(data: &[u8], now: DateTime<Utc>, calendar: Option<&Calendar>) -> Option<Vec<Component>> {
    let feed: Value = serde_json::from_slice(data).ok()?;
    let mut components = lenient(feed.get("components"), |service| {
        let id = text(service, "service")?;
        let name = match id.as_str() {
            "console" => "Console API",
            "logs" => "Request logs",
            "inference" => "Inference API",
            "go" => "Go",
            "payg" => "Pay-as-you-go",
            "free" => "Free inference",
            _ => &id,
        };
        Some(Component::new(id.clone(), name, State::from_feed(&text(service, "status")?)))
    });
    if components.is_empty() { return None; }
    if let Some(calendar) = calendar {
        const HOURS: u8 = 3;
        const COUNT: i64 = 56;
        let size = i64::from(HOURS) * 3600;
        let first = now.timestamp().div_euclid(size) * size - (COUNT - 1) * size;
        let mut history = HashMap::new();
        if let Some(buckets) = feed.get("history").and_then(Value::as_array) {
            for bucket in buckets {
                if let Some((start, services)) = bucket.get("start").and_then(Value::as_i64).zip(bucket.get("services").and_then(Value::as_object)) {
                    history.entry(start).or_insert(services);
                }
            }
        }
        for component in &mut components {
            component.slots = Some(SlotRange { start: DateTime::from_timestamp(first, 0)?, hours: HOURS });
            component.days = (0..COUNT).filter_map(|index| {
                let start = first + index * size;
                let date = calendar.date(DateTime::from_timestamp(start, 0)?);
                let state = history.get(&(start * 1000)).and_then(|services| services.get(&component.id))
                    .and_then(Value::as_str).filter(|word| !word.eq_ignore_ascii_case("unknown")).map(State::from_feed);
                Some(Day { date, state, rgb: None })
            }).collect();
        }
    }
    Some(components)
}

pub(super) fn gemini(data: &[u8], now: DateTime<Utc>, days: Option<&[DayRange]>) -> Option<Vec<Component>> {
    const PRODUCT: &str = "deUeOEPYanfJ9w8cpyBJ";
    let feed: Vec<Value> = serde_json::from_slice(data).ok()?;
    let mut impacts = Vec::new();
    let mut recognised = feed.is_empty();
    for incident in feed {
        let Some(products) = incident.get("affected_products").and_then(Value::as_array) else { continue };
        let affects_gemini = products.iter().any(|product| product.get("id").and_then(Value::as_str) == Some(PRODUCT));
        let start = incident.get("begin").and_then(Value::as_str).and_then(timestamp);
        recognised |= start.is_some();
        if !affects_gemini {
            continue;
        }
        let start = start?;
        let end = match incident.get("end") {
            Some(value) if !value.is_null() => Some(timestamp(value.as_str()?)?),
            _ => None,
        };
        let state = match incident.get("status_impact").and_then(Value::as_str) {
            Some("SERVICE_OUTAGE") => State::FullOutage,
            Some("SERVICE_DISRUPTION") => State::PartialOutage,
            Some("SERVICE_INFORMATION") => State::Degraded,
            _ => State::Unrecognised,
        };
        impacts.push(Impact { component_id: PRODUCT.into(), start, end, state });
    }
    if !recognised { return None; }
    let state = impacts.iter().filter(|impact| impact.start <= now && impact.end.is_none_or(|end| end > now))
        .map(|impact| impact.state).max_by_key(|state| state.severity()).unwrap_or(State::Operational);
    let components = vec![Component::new(PRODUCT, "Gemini Code Assist", state)];
    Some(match days {
        Some(days) => applying_history(&impacts, &HashMap::new(), &HashMap::new(), days, now, components),
        None => components,
    })
}
