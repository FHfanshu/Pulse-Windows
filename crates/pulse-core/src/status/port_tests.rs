use super::*;
use crate::outage::OutageMemory;

#[test]
fn statuspage_uses_component_ids_and_keeps_shared_feeds_separate() {
    let data = br#"{"components":[
        {"id":"kfqc4mfdkrqx","name":"Factory API","status":"operational"},
        {"id":"mirrored","name":"Anthropic","status":"major_outage","group_id":"c9sjq8nsz2kq"},
        {"id":"rflc60xp5jp2","name":"IDE renamed","status":"DEGRADED_PERFORMANCE"},
        {"id":"sm5wkcnqkvr9","name":"Grok Bot","status":"major_outage"},
        {"id":"kimi-model","name":"Kimi model","status":"OPERATIONAL","group_id":"cyrtlddz0q8c"},
        {"id":"8psr5dfdld0s","name":"Moonshot API","status":"OUTAGE","group_id":"87jpctq5cp71"}
    ]}"#;
    let components = statuspage_components(data).unwrap();
    assert!(!StatusPage::Factory.shows(&components[1]));
    assert!(StatusPage::Cursor.notifies_about(&components[2]));
    assert_eq!(components[2].state, State::Degraded);
    assert!(!StatusPage::Cursor.shows(&components[3]));
    let kimi = select(StatusPage::KimiCode, components.clone()).unwrap();
    let moonshot = select(StatusPage::Moonshot, components).unwrap();
    assert_eq!(kimi[0].id, "kimi-model");
    assert_eq!(moonshot[0].id, "8psr5dfdld0s");
    let mut memory = OutageMemory::default();
    assert!(memory.changes(&kimi, StatusPage::KimiCode).is_empty());
    assert_eq!(memory.changes(&moonshot, StatusPage::Moonshot).worse.len(), 1);
    assert_eq!(memory.announced.keys().collect::<Vec<_>>(), ["moonshot"]);
}

#[test]
fn incident_io_preserves_standalone_rows_groups_and_chart_only() {
    assert_eq!(incident_endpoint(StatusPage::Amp).as_str(), "https://ampcodestatus.com/proxy/ampcodestatus.com");
    let data = br#"{"summary":{"display_uptime_mode":"chart_only",
        "affected_components":[{"component_id":"code","status":"partial_outage"}],
        "structure":{"items":[
            {"group":{"name":"Codex","components":[{"component_id":"code","name":"Codex API"}]}},
            {"group":{"name":"APIs","components":[{"component_id":"api","name":"API"}]}},
            {"component":{"component_id":"01KBQ3ZK9NMBWKR7DY9H7NQ17D","name":"Amp"}},
            {"group":{"name":"hidden","hidden":true,"components":[{"component_id":"hide","name":"Hidden"}]}}
        ]}}}"#;
    let (components, shows_uptime) = incident_io_summary(data).unwrap();
    assert!(!shows_uptime);
    assert_eq!(components.len(), 3);
    assert_eq!(select(StatusPage::OpenAi, components.clone()).unwrap()[0].state, State::PartialOutage);
    assert_eq!(select(StatusPage::OpenAiPlatform, components.clone()).unwrap()[0].id, "api");
    assert_eq!(select(StatusPage::Amp, components.clone()).unwrap()[0].name, "Amp");
    assert!(matches!(select(StatusPage::Copilot, components), Err(ReadFailure::Empty)));
}

#[test]
fn open_code_uses_utc_slots_and_keeps_unknown_history_empty() {
    let data = br#"{"components":[{"service":"go","status":"degraded"},{"service":"new","status":"operational"}],
        "history":[{"start":1792033200000,"services":{"go":"degraded"}},{"start":1792022400000,"services":{"go":"unknown"}}]}"#;
    let now = DateTime::from_timestamp(1_792_036_800, 0).unwrap();
    let calendar = Calendar::utc(2);
    let components = provider_feeds::open_code(data, now, Some(&calendar)).unwrap();
    let go = &components[0];
    assert_eq!(go.name, "Go");
    assert_eq!(go.slots.unwrap().hours, 3);
    assert_eq!(go.slots.unwrap().start.timestamp() + 55 * 10_800, 1_792_033_200);
    assert_eq!(go.days.len(), 56);
    assert_eq!(go.days[54].state, None);
    assert_eq!(go.days[55].state, Some(State::Degraded));
    assert!(StatusPage::OpenCodeGo.notifies_about(go));
    assert!(!StatusPage::OpenCodeGo.notifies_about(&components[1]));
    assert!(provider_feeds::open_code(data, now, None).unwrap()[0].days.is_empty());
}

#[test]
fn gemini_only_counts_gemini_code_assist_incidents() {
    let data = br#"[
        {"begin":"2026-10-14T10:00:00Z","end":null,"status_impact":"SERVICE_DISRUPTION",
         "affected_products":[{"id":"deUeOEPYanfJ9w8cpyBJ"}]},
        {"begin":"2026-10-12T10:00:00Z","end":"2026-10-12T11:00:00Z","status_impact":"SERVICE_OUTAGE",
         "affected_products":[{"id":"deUeOEPYanfJ9w8cpyBJ"}]},
        {"begin":"2026-10-15T01:00:00Z","end":null,"status_impact":"SERVICE_OUTAGE","affected_products":[{"id":"storage"}]}
    ]"#;
    let now = timestamp("2026-10-15T12:00:00Z").unwrap();
    let days = calendar_days(now, 4, &Calendar::utc(2));
    let result = provider_feeds::gemini(data, now, Some(&days)).unwrap().remove(0);
    assert_eq!(result.state, State::PartialOutage);
    assert_eq!(result.days.into_iter().map(|day| day.state.unwrap()).collect::<Vec<_>>(),
        [State::FullOutage, State::Operational, State::PartialOutage, State::PartialOutage]);
    assert_eq!(provider_feeds::gemini(b"[]", now, None).unwrap()[0].state, State::Operational);
    assert!(provider_feeds::gemini(b"{}", now, None).is_none());
}
