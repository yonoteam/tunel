//! JSON mutation primitives shared by the conformance-vector generators.

use serde_json::{json, Value};

/// Every member path of a value, in a stable order, and every object in it.
pub fn walk(value: &Value, prefix: &str, members: &mut Vec<String>, objects: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            objects.push(prefix.to_string());
            for (key, child) in map {
                let path = format!("{prefix}/{}", escape(key));
                members.push(path.clone());
                walk(child, &path, members, objects);
            }
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                let path = format!("{prefix}/{index}");
                members.push(path.clone());
                walk(child, &path, members, objects);
            }
        }
        _ => {}
    }
}

pub fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

pub fn unescape(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

pub fn without(root: &Value, pointer: &str) -> Value {
    let mut out = root.clone();
    let cut = pointer.rfind('/').expect("a member pointer has a parent");
    let token = unescape(&pointer[cut + 1..]);
    match out.pointer_mut(&pointer[..cut]).expect("a parent exists") {
        Value::Object(map) => {
            map.remove(&token);
        }
        Value::Array(items) => {
            items.remove(token.parse::<usize>().expect("an array token is an index"));
        }
        other => unreachable!("a member of {other}"),
    }
    out
}

pub fn with(root: &Value, pointer: &str, value: Value) -> Value {
    let mut out = root.clone();
    *out.pointer_mut(pointer).expect("a member exists") = value;
    out
}

pub fn with_surplus(root: &Value, object: &str, field: &str) -> Value {
    let mut out = root.clone();
    let target = out.pointer_mut(object).expect("an object exists");
    target
        .as_object_mut()
        .expect("an object")
        .insert(field.into(), json!("x"));
    out
}

/// The canonical wrong type for a value: one substitution per JSON type, so
/// that "a field of the wrong type" is derived rather than chosen per field.
///
/// A boolean becomes the string `"false"`, the defect the strict parse
/// prevents: a lenient parse read that string through a default and acted on
/// the result.
pub fn wrong_type(value: &Value) -> Value {
    match value {
        Value::String(_) => json!(7),
        Value::Number(_) => json!("7"),
        Value::Bool(_) => json!("false"),
        Value::Array(_) => json!("not-a-list"),
        Value::Object(_) => json!("not-an-object"),
        Value::Null => json!(7),
    }
}

/// A pointer as an id fragment: `/entries/0/name` becomes `entries.0.name`.
pub fn label(pointer: &str) -> String {
    pointer.trim_start_matches('/').replace('/', ".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_lists_members_and_objects_in_order() {
        let mut members = vec![];
        let mut objects = vec![];
        walk(
            &json!({"a":{"b/c":[{"d":1}]}}),
            "",
            &mut members,
            &mut objects,
        );
        assert_eq!(
            members,
            vec![
                "/a".to_string(),
                "/a/b~1c".to_string(),
                "/a/b~1c/0".to_string(),
                "/a/b~1c/0/d".to_string()
            ]
        );
        assert_eq!(
            objects,
            vec!["".to_string(), "/a".to_string(), "/a/b~1c/0".to_string()]
        );
    }

    #[test]
    fn escape_and_unescape_round_trip_tilde_and_slash() {
        assert_eq!(escape("a~/b"), "a~0~1b");
        assert_eq!(unescape("a~0~1b"), "a~/b");
        assert_eq!(escape("~1"), "~01");
        assert_eq!(unescape("~01"), "~1");
    }

    #[test]
    fn without_removes_an_escaped_member_and_an_array_index() {
        assert_eq!(without(&json!({"a/b":1,"c":2}), "/a~1b"), json!({"c":2}));
        assert_eq!(without(&json!({"l":[1,2]}), "/l/0"), json!({"l":[2]}));
    }

    #[test]
    fn with_replaces_the_member_at_a_pointer() {
        assert_eq!(
            with(&json!({"a":{"b":1}}), "/a/b", json!(null)),
            json!({"a":{"b":null}})
        );
    }

    #[test]
    fn with_surplus_adds_the_named_field() {
        assert_eq!(
            with_surplus(&json!({"o":{}}), "/o", "later"),
            json!({"o":{"later":"x"}})
        );
    }

    #[test]
    fn wrong_type_substitutes_one_type_per_json_type() {
        assert_eq!(wrong_type(&json!("value")), json!(7));
        assert_eq!(wrong_type(&json!(7)), json!("7"));
        assert_eq!(wrong_type(&json!(true)), json!("false"));
        assert_eq!(wrong_type(&json!([1])), json!("not-a-list"));
        assert_eq!(wrong_type(&json!({"a":1})), json!("not-an-object"));
        assert_eq!(wrong_type(&Value::Null), json!(7));
    }

    #[test]
    fn label_turns_a_pointer_into_a_dotted_id() {
        assert_eq!(label("/questions/0/label"), "questions.0.label");
    }
}
