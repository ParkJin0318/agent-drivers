use agent_protocol::{PlanUsage, PlanUsageLimit, jarr, jget, jnum, jstr, plan_reset_label, t, tc};
use jskit::{Num, num};
use serde_json::Value;

fn known_window(window: &str) -> Option<(String, i64)> {
    match window {
        "5h" => Some((t!("5-hour limit"), 0)),
        "weekly" => Some((tc!("quota", "Weekly"), 1)),
        _ => None,
    }
}

pub fn agy_plan_usage(reply: &Value, now: i64) -> PlanUsage {
    let summary = jget(reply, &["response"]).filter(|response| !response.is_null()).unwrap_or(reply);
    let mut limits = Vec::new();
    for group in jarr(jget(summary, &["groups"])).into_iter().flatten() {
        let name = jstr(jget(group, &["displayName"]));
        let mut buckets: Vec<(i64, PlanUsageLimit)> = jarr(jget(group, &["buckets"]))
            .into_iter()
            .flatten()
            .filter_map(|bucket| {
                let remaining = jnum(jget(bucket, &["remainingFraction"]))?;
                let window = jstr(jget(bucket, &["window"])).unwrap_or("");
                let (label, order) = known_window(window).unwrap_or_else(|| (jstr(jget(bucket, &["displayName"])).unwrap_or(window).to_owned(), 9));
                let limit = PlanUsageLimit {
                    label: name.map_or(label.clone(), |name| format!("{label} · {name}")),
                    utilization: Num(num::round((1.0 - remaining).clamp(0.0, 1.0) * 1000.0) / 10.0),
                    resets_at: jstr(jget(bucket, &["resetTime"])).map(plan_reset_label),
                };
                Some((order, limit))
            })
            .collect();
        buckets.sort_by_key(|(order, _)| *order);
        limits.extend(buckets.into_iter().map(|(_, limit)| limit));
    }
    let note = limits.is_empty().then(|| t!("No limits apply right now."));
    PlanUsage { subscription: None, limits, note, fetched_at: now }
}
