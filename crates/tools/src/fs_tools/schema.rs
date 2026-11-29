use std::collections::BTreeMap;

use serde_json::Value;

pub(crate) fn build_object_schema(
    properties: Vec<(&str, Value)>,
    required: &[&str],
) -> BTreeMap<String, Value> {
    let mut props_map = serde_json::Map::new();
    let sorted_props: BTreeMap<&str, Value> = properties.into_iter().collect();
    for (k, v) in sorted_props {
        props_map.insert(k.to_owned(), v);
    }

    let mut req_vec: Vec<Value> = required
        .iter()
        .map(|s| Value::String((*s).to_owned()))
        .collect();
    req_vec.sort_by(|a, b| a.as_str().cmp(&b.as_str()));

    let mut root = BTreeMap::new();
    root.insert("additionalProperties".to_owned(), Value::Bool(false));
    root.insert("properties".to_owned(), Value::Object(props_map));
    root.insert("required".to_owned(), Value::Array(req_vec));
    root.insert("type".to_owned(), Value::String("object".to_owned()));
    root
}
