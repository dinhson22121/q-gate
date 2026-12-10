use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldChange {
    pub field: String,
    pub from: Option<Value>,
    pub to: Option<Value>,
}

pub fn changes(a: &Value, b: &Value) -> Vec<FieldChange> {
    let (left, right) = (leaves(a), leaves(b));
    let mut paths: Vec<&String> = left.keys().chain(right.keys()).collect();
    paths.sort();
    paths.dedup();
    paths
        .into_iter()
        .filter(|path| left.get(*path) != right.get(*path))
        .map(|path| FieldChange {
            field: path.clone(),
            from: left.get(path).map(|v| (*v).clone()),
            to: right.get(path).map(|v| (*v).clone()),
        })
        .collect()
}

pub fn changed_paths(a: &Value, b: &Value) -> Vec<String> {
    changes(a, b).into_iter().map(|change| change.field).collect()
}

fn leaves(value: &Value) -> BTreeMap<String, &Value> {
    let mut out = BTreeMap::new();
    collect_leaves(value, String::new(), &mut out);
    out
}

fn collect_leaves<'a>(value: &'a Value, prefix: String, out: &mut BTreeMap<String, &'a Value>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
                collect_leaves(child, path, out);
            }
        }
        leaf => {
            out.insert(prefix, leaf);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reports_added_removed_and_changed_leaves_in_path_order() {
        let a = json!({"gate": {"fail_on": "minor"}, "checks": [1], "gone": true});
        let b = json!({"gate": {"fail_on": "major"}, "checks": [1], "new": 2});
        let found = changes(&a, &b);
        let fields: Vec<&str> = found.iter().map(|c| c.field.as_str()).collect();
        assert_eq!(fields, ["gate.fail_on", "gone", "new"]);
        assert_eq!(found[0].from, Some(json!("minor")));
        assert_eq!(found[0].to, Some(json!("major")));
        assert_eq!(found[1].to, None);
        assert_eq!(found[2].from, None);
        assert_eq!(changed_paths(&a, &a), Vec::<String>::new());
    }
}
