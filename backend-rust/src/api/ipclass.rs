//! Port of `webman/app/service/IpClassification.php`, itself a port of
//! `backend/internal/ipcheck/voting.go`.
//!
//! Responses rewrite `classification.state` and `attributes` from the stored
//! type evidence whenever the classification IP matches the result IP. Skipping
//! this makes the Rust API disagree with the legacy API on identical rows.

use serde_json::{Map, Value};

use super::presenter::{Obj, as_object, php_string};

pub const TYPE_LABELS: &[&str] = &[
    "住宅IP",
    "商业宽带",
    "机房IP",
    "移动网络",
    "教育IP",
    "政府IP",
    "银行网络",
    "组织网络",
    "军事网络",
    "图书馆网络",
    "CDN",
    "搜索引擎",
    "保留IP",
    "其他网络",
];

const NOISE_LABELS: &[&str] = &["性质争议", "性质未知", "类型未知", "类型待确认"];

pub fn normalize(result: &Obj) -> Obj {
    let mut out = result.clone();
    let Some(classification) = out.get("classification").filter(|v| v.is_object()) else {
        return out;
    };
    let classification = as_object(classification).clone();
    let Some(types) = classification.get("types").and_then(Value::as_array) else {
        return out;
    };
    if types.is_empty() {
        return out;
    }
    let class_ip = classification.get("ip").map(php_string).unwrap_or_default();
    let result_ip = out.get("ip").map(php_string).unwrap_or_default();
    if class_ip != result_ip {
        return out;
    }

    let summary = summary_type(types);
    let mut classification = classification;
    classification.insert("state".into(), Value::String(state(&summary).into()));
    out.insert("classification".into(), Value::Object(classification));
    let original = out
        .get("attributes")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| php_string(item))
                .collect::<Vec<String>>()
        })
        .unwrap_or_default();
    out.insert(
        "attributes".into(),
        Value::Array(
            attributes(&original, &summary)
                .into_iter()
                .map(Value::String)
                .collect(),
        ),
    );
    out
}

/// One vote per provider (usageType first, companyType fallback). Ties prefer
/// 住宅IP > 商业宽带 > 机房IP; no votes means 类型未知.
pub fn summary_type(types: &[Value]) -> String {
    let mut counts: Vec<(String, usize)> = Vec::new();
    let mut providers: Vec<String> = Vec::new();
    for item in types {
        let row = as_object(item);
        let provider = field(row, "provider");
        if providers.contains(&provider) {
            continue;
        }
        providers.push(provider);
        let mut label = field(row, "usageType");
        if label.is_empty() {
            label = field(row, "companyType");
        }
        if label.is_empty() {
            continue;
        }
        match counts.iter_mut().find(|(name, _)| name == &label) {
            Some((_, count)) => *count += 1,
            None => counts.push((label, 1)),
        }
    }

    let mut winner = String::new();
    let mut best = 0usize;
    let mut tied = false;
    for (label, count) in &counts {
        if *count > best {
            winner = label.clone();
            best = *count;
            tied = false;
        } else if *count == best {
            tied = true;
        }
    }
    if best == 0 {
        return "类型未知".into();
    }
    if tied {
        if count_of(&counts, "住宅IP") == best {
            return "住宅IP".into();
        }
        if count_of(&counts, "商业宽带") == best {
            return "商业宽带".into();
        }
        return "机房IP".into();
    }
    winner
}

fn count_of(counts: &[(String, usize)], label: &str) -> usize {
    counts
        .iter()
        .find(|(name, _)| name == label)
        .map(|(_, count)| *count)
        .unwrap_or(0)
}

pub fn state(summary: &str) -> &'static str {
    match summary {
        "住宅IP" => "residential",
        "机房IP" => "datacenter",
        _ => "unknown",
    }
}

pub fn attributes(original: &[String], summary: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for label in original {
        if NOISE_LABELS.contains(&label.as_str()) {
            continue;
        }
        if TYPE_LABELS.contains(&label.as_str()) {
            continue;
        }
        push_unique(&mut out, label);
    }
    push_unique(&mut out, summary);
    out
}

fn push_unique(out: &mut Vec<String>, label: &str) {
    if !label.is_empty() && !out.iter().any(|item| item == label) {
        out.push(label.to_string());
    }
}

fn field(row: &Obj, key: &str) -> String {
    row.get(key).map(php_string).unwrap_or_default()
}

// Re-exported helper for callers that build the synthetic facts payload.
pub fn synthetic(ip: &str, classification: Option<&Value>, attributes: &[Value]) -> Obj {
    let mut obj = Map::new();
    obj.insert("ip".into(), Value::String(ip.to_string()));
    obj.insert(
        "classification".into(),
        classification.cloned().unwrap_or(Value::Null),
    );
    obj.insert("attributes".into(), Value::Array(attributes.to_vec()));
    obj
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn datacenter_wins_plain_majority() {
        let types = vec![
            json!({"provider": "a", "usageType": "机房IP"}),
            json!({"provider": "b", "usageType": "机房IP"}),
            json!({"provider": "c", "companyType": "住宅IP"}),
        ];
        assert_eq!(summary_type(&types), "机房IP");
        assert_eq!(state("机房IP"), "datacenter");
    }

    #[test]
    fn tie_prefers_residential() {
        let types = vec![
            json!({"provider": "a", "usageType": "机房IP"}),
            json!({"provider": "b", "usageType": "住宅IP"}),
        ];
        assert_eq!(summary_type(&types), "住宅IP");
    }

    #[test]
    fn duplicate_provider_counts_once() {
        let types = vec![
            json!({"provider": "a", "usageType": "住宅IP"}),
            json!({"provider": "a", "usageType": "住宅IP"}),
            json!({"provider": "b", "usageType": "机房IP"}),
        ];
        // Both providers have one vote -> tie -> residential.
        assert_eq!(summary_type(&types), "住宅IP");
    }

    #[test]
    fn attributes_drop_noise_and_type_labels() {
        let original = vec![
            "住宅IP".to_string(),
            "性质未知".to_string(),
            "美国".to_string(),
            "美国".to_string(),
        ];
        assert_eq!(attributes(&original, "机房IP"), vec!["美国", "机房IP"]);
    }

    #[test]
    fn normalize_requires_same_ip() {
        let value = json!({
            "ip": "1.1.1.1",
            "classification": {"ip": "2.2.2.2", "types": [{"provider": "a", "usageType": "住宅IP"}]},
            "attributes": []
        });
        let obj = as_object(&value).clone();
        let out = normalize(&obj);
        assert_eq!(out["classification"]["ip"], "2.2.2.2");
        assert!(out["classification"].get("state").is_none());
    }
}
