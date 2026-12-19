// Windows registry entries from upstream Providers/Status/StatusPage.swift.
use serde::{Deserialize, Serialize};

use super::Component;
use crate::provider::Provider;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StatusPage {
    OpenAi, Claude, DeepSeek, Cursor, Copilot, Windsurf, Augment, Factory, Minimax,
    KimiCode, Moonshot, Warp, OpenAiPlatform, Amp, OpenCodeGo, Gemini,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FeedKind { Statuspage, IncidentIo, Flashcat, OpenCode, GoogleCloud }

#[derive(Clone, Copy)]
enum Rule {
    All,
    Ids(&'static [&'static str]),
    Group(&'static str),
    ExceptId(&'static str),
    ExceptGroup(&'static str),
    NameContains(&'static str),
}

impl Rule {
    fn matches(self, component: &Component) -> bool {
        match self {
            Self::All => true,
            Self::Ids(ids) => ids.contains(&component.id.as_str()),
            Self::Group(group) => component.group.as_deref() == Some(group),
            Self::ExceptId(id) => component.id != id,
            Self::ExceptGroup(group) => component.group.as_deref() != Some(group),
            Self::NameContains(part) => component.name.contains(part),
        }
    }
}

struct Page {
    provider: Provider,
    address: &'static str,
    company: &'static str,
    feed: FeedKind,
    shows: Rule,
    notifies: Rule,
}

impl StatusPage {
    pub const ALL: [Self; 16] = [
        Self::OpenAi, Self::Claude, Self::DeepSeek, Self::Cursor, Self::Copilot,
        Self::Windsurf, Self::Augment, Self::Factory, Self::Minimax, Self::KimiCode,
        Self::Moonshot, Self::Warp, Self::OpenAiPlatform, Self::Amp, Self::OpenCodeGo, Self::Gemini,
    ];

    fn page(self) -> Page {
        use FeedKind::*;
        use Rule::*;
        let (provider, address, company, feed, shows, notifies) = match self {
            Self::OpenAi => (Provider::Codex, "https://status.openai.com", "OpenAI", IncidentIo, Group("Codex"), All),
            Self::Claude => (Provider::ClaudeCode, "https://status.claude.com", "Anthropic", Statuspage, All, Ids(&["yyzkbfz2thpt", "k8w3r06qmzrp"])),
            Self::DeepSeek => (Provider::DeepSeek, "https://status.deepseek.com", "DeepSeek", Flashcat, All, NameContains("API")),
            Self::Cursor => (Provider::Cursor, "https://status.cursor.com", "Cursor", Statuspage, ExceptId("sm5wkcnqkvr9"), Ids(&["rflc60xp5jp2", "vsny1qv7v86c", "mwv1g9sc7kdh"])),
            Self::Copilot => (Provider::Copilot, "https://www.githubstatus.com", "GitHub", Statuspage, Ids(&["pjmpxvq2cmr2", "cnnb39dkkk82"]), All),
            Self::Windsurf => (Provider::Windsurf, "https://status.windsurf.com", "Windsurf", Statuspage, Ids(&["r5wf1ykd7y1m", "8q19cygxvshj"]), All),
            Self::Augment => (Provider::Augment, "https://status.augmentcode.com", "Augment Code", Statuspage, All, Ids(&["1k3gvg4j889s"])),
            Self::Factory => (Provider::Factory, "https://status.factory.ai", "Factory", Statuspage, ExceptGroup("c9sjq8nsz2kq"), Ids(&["kfqc4mfdkrqx", "jfcmwr3grbyc", "z1frly8fm1l5"])),
            Self::Minimax => (Provider::Minimax, "https://status.minimax.io", "MiniMax", Statuspage, All, Ids(&["pr0d8qr59svt"])),
            Self::KimiCode => (Provider::KimiCode, "https://status.moonshot.cn", "Moonshot AI", Statuspage, Group("cyrtlddz0q8c"), All),
            Self::Moonshot => (Provider::Moonshot, "https://status.moonshot.cn", "Moonshot AI", Statuspage, Group("87jpctq5cp71"), Ids(&["8psr5dfdld0s", "pjrph68g94yr"])),
            Self::Warp => (Provider::Warp, "https://status.warp.dev", "Warp", Statuspage, All, Ids(&["z7hlxwbqx7ry", "z90zfbttkx9f", "7z5yq9wznb4f"])),
            Self::OpenAiPlatform => (Provider::OpenAiPlatform, "https://status.openai.com", "OpenAI", IncidentIo, Group("APIs"), All),
            Self::Amp => (Provider::Amp, "https://ampcodestatus.com", "Amp", IncidentIo, Ids(&["01KBQ3ZK9NMBWKR7DY9H7NQ17D", "01M0WN9KPF89TDEHSPQ918XHTH"]), All),
            Self::OpenCodeGo => (Provider::OpenCodeGo, "https://status.opencode.ai", "OpenCode", OpenCode, All, Ids(&["go"])),
            Self::Gemini => (Provider::Gemini, "https://status.cloud.google.com", "Google Cloud", GoogleCloud, All, All),
        };
        Page { provider, address, company, feed, shows, notifies }
    }

    pub fn address(self) -> &'static str { self.page().address }

    pub fn host(self) -> &'static str { self.address().trim_start_matches("https://") }

    pub fn company(self) -> &'static str { self.page().company }

    pub fn provider(self) -> Provider { self.page().provider }

    pub fn for_provider(provider: Provider) -> Option<Self> {
        Self::ALL.into_iter().find(|page| page.provider() == provider)
    }

    pub fn feed(self) -> FeedKind { self.page().feed }

    pub fn shows(self, component: &Component) -> bool { self.page().shows.matches(component) }

    pub fn notifies_about(self, component: &Component) -> bool {
        self.shows(component) && self.page().notifies.matches(component)
    }

    pub fn day_count(self) -> usize {
        match self {
            Self::OpenAi | Self::OpenAiPlatform => 91,
            Self::OpenCodeGo => 7,
            _ => 90,
        }
    }
}
