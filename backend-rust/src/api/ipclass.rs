//! Port of `webman/app/service/IpClassification.php`, itself a port of
//! `backend/internal/ipcheck/voting.go`.
//!
//! Responses rewrite `classification.state` and `attributes` from the stored
//! type evidence whenever the classification IP matches the result IP. Skipping
//! this makes the Rust API disagree with the legacy API on identical rows.

use serde_json::{Map, Value};

use super::presenter::{Obj, as_object, php_string};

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
    if class_ip.is_empty() || class_ip != result_ip {
        out.remove("classification");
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

fn summary_type(types: &[Value]) -> String {
    let typed: Vec<crate::ipcheck::TypeEvidence> = types
        .iter()
        .cloned()
        .filter_map(|value| serde_json::from_value(value).ok())
        .collect();
    crate::ipcheck::summary_type(&typed)
}

fn state(summary: &str) -> &'static str {
    crate::ipcheck::classification_state(summary)
}

fn attributes(original: &[String], summary: &str) -> Vec<String> {
    crate::ipcheck::classification_labels(original, summary)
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
    fn tie_is_conflict() {
        let types = vec![
            json!({"provider": "a", "usageType": "机房IP"}),
            json!({"provider": "b", "usageType": "住宅IP"}),
        ];
        assert_eq!(summary_type(&types), "性质争议");
    }

    #[test]
    fn duplicate_provider_counts_once() {
        let types = vec![
            json!({"provider": "a", "usageType": "住宅IP"}),
            json!({"provider": "a", "usageType": "住宅IP"}),
            json!({"provider": "b", "usageType": "机房IP"}),
        ];
        // Both providers have one vote -> conflict.
        assert_eq!(summary_type(&types), "性质争议");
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
        assert!(!out.contains_key("classification"));
    }
}
