use jskit::Num;
use jskit::intl::{DateOptions, Style};
use serde::{Deserialize, Serialize};

use crate::i18n::date_formatter;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanUsageLimit {
    pub label: String,
    pub utilization: Num,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<String>,
    pub limits: Vec<PlanUsageLimit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub fetched_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalTokenUsage {
    pub input_tokens: i64,
    pub cache_read_tokens: i64,
    pub output_tokens: i64,
    pub total_tokens: i64,
    pub turns: i64,
    pub models: Vec<String>,
    pub month_label: String,
}

pub fn subscription_label(raw: Option<&str>) -> Option<String> {
    let trimmed = jskit::text::trim(raw?);
    if trimmed.is_empty() {
        return None;
    }
    Some(match trimmed.to_lowercase().as_str() {
        "max" => "Claude Max".to_owned(),
        "pro" => "Claude Pro".to_owned(),
        "team" => "Claude Team".to_owned(),
        "enterprise" => "Claude Enterprise".to_owned(),
        _ => format!("Claude {trimmed}"),
    })
}

pub fn plan_reset_label(resets_at: &str) -> String {
    let Some(at) = jskit::time::parse(resets_at) else { return resets_at.to_owned() };
    let options = DateOptions {
        month: Some(Style::Long),
        day: Some(Style::Numeric),
        hour: Some(Style::TwoDigit),
        minute: Some(Style::TwoDigit),
        hour12: Some(false),
        ..DateOptions::default()
    };
    date_formatter(&options, at)
}
